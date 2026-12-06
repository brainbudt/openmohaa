/*
===========================================================================
Copyright (C) 1999-2005 Id Software, Inc.

This file is part of Quake III Arena source code.

Quake III Arena source code is free software; you can redistribute it
and/or modify it under the terms of the GNU General Public License as
published by the Free Software Foundation; either version 2 of the License,
or (at your option) any later version.

Quake III Arena source code is distributed in the hope that it will be
useful, but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with Quake III Arena source code; if not, write to the Free Software
Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA  02110-1301  USA
===========================================================================
*/
// world.c -- world query functions

#include "server.h"
#ifdef USE_RUST_CORE
#include "mohaa_rust_sim.h"
#endif
#include "../corepp/tiki.h"

#if defined(USE_RUST_CORE) && defined(__APPLE__)
__attribute__((used, visibility("default"))) const MohaaSimApi MohaaSimHostApiV1 = {
    .index_new = mohaa_sim_index_new,
    .index_free = mohaa_sim_index_free,
    .frontier_new = mohaa_sim_frontier_new,
    .frontier_free = mohaa_sim_frontier_free,
    .emitters_new = mohaa_sim_emitters_new,
    .emitters_free = mohaa_sim_emitters_free,
    .effects_new = mohaa_sim_effects_new,
    .effects_free = mohaa_sim_effects_free,
    .index_get = mohaa_sim_index_get,
    .index_intern = mohaa_sim_index_intern,
    .index_set = mohaa_sim_index_set,
    .index_remove_slot = mohaa_sim_index_remove_slot,
    .frontier_put = mohaa_sim_frontier_put,
    .frontier_pop = mohaa_sim_frontier_pop,
    .frontier_remove = mohaa_sim_frontier_remove,
    .frontier_clear = mohaa_sim_frontier_clear,
    .emitters_register = mohaa_sim_emitters_register,
    .emitters_clear = mohaa_sim_emitters_clear,
    .emitters_next = mohaa_sim_emitters_next,
    .effects_post = mohaa_sim_effects_post,
    .effects_pop = mohaa_sim_effects_pop,
    .effects_due = mohaa_sim_effects_due,
    .archive_intern = mohaa_sim_archive_intern,
    .archive_get = mohaa_sim_archive_get,
    .archive_close = mohaa_sim_archive_close,
    .listener_after_tail = mohaa_sim_listener_after_tail,
    .visible = mohaa_sim_visible,
    .trace_bounds = mohaa_sim_trace_bounds,
};
#endif

/*
================
SV_ClipHandleForEntity

Returns a headnode that can be used for testing or clipping to a
given entity.  If the entity is a bsp model, the headnode will
be returned, otherwise a custom box tree will be constructed.
================
*/
clipHandle_t SV_ClipHandleForEntity( const gentity_t *ent ) {
	if ( ent->r.bmodel && ent->solid != SOLID_BBOX ) {
		// explicit hulls in the BSP model
		return CM_InlineModel( ent->s.modelindex );
	}

	// create a temp tree from bounding box sizes
	return CM_TempBoxModel( ent->r.mins, ent->r.maxs, ent->r.contents );
}



/*
===============================================================================

ENTITY CHECKING

To avoid linearly searching through lists of entities during environment testing,
the world is carved up with an evenly spaced, axially aligned bsp tree.  Entities
are kept in chains either at the final leafs, or at the first node that splits
them, which prevents having to deal with multiple fragments of a single entity.

===============================================================================
*/

typedef struct worldSector_s {
	int		axis;		// -1 = leaf node
	float	dist;
	struct worldSector_s	*children[2];
	int		headAll;	// head entity index of all entities in sector (-1 = empty)
	int		headSolid;	// head entity index of solid entities in sector (-1 = empty)
} worldSector_t;

typedef struct svSectorEnt_s {
	vec3_t	absmin;
	vec3_t	absmax;
	int		solid;
	int		contents;
	int		nextAll;
	int		nextSolid;
} svSectorEnt_t;

typedef struct svLinkCache_s {
	int			prevAll;
	int			prevSolid;
	int			sectorIndex;
	qboolean	inSolidList;
	qboolean	valid;
	vec3_t		absmin;
	vec3_t		absmax;
	int			solid;
	int			contents;
	qboolean	bmodel;
	int			modelindex;
	int			svFlags;
} svLinkCache_t;

#define	AREA_DEPTH	6
#define	AREA_NODES	128

static const double SV_SURFACE_CLIP_EPSILON = 0.125;

worldSector_t	sv_worldSectors[AREA_NODES];
int			sv_numworldSectors;
static svSectorEnt_t	sv_sectorEnts[MAX_GENTITIES];
static svLinkCache_t	sv_linkCache[MAX_GENTITIES];


/*
===============
SV_SectorList_f
===============
*/
void SV_SectorList_f( void ) {
	int				i, c, idx;
	worldSector_t	*sec;

	for ( i = 0 ; i < sv_numworldSectors ; i++ ) {
		sec = &sv_worldSectors[i];

		c = 0;
		for ( idx = sec->headAll ; idx != -1 ; idx = sv_sectorEnts[idx].nextAll ) {
			c++;
		}
		Com_Printf( "sector %i: %i entities\n", i, c );
	}
}

/*
===============
SV_CreateworldSector

Builds a uniformly subdivided tree for the given world size
===============
*/
static worldSector_t *SV_CreateworldSector( int depth, vec3_t mins, vec3_t maxs ) {
	worldSector_t	*anode;
	vec3_t		size;
	vec3_t		mins1, maxs1, mins2, maxs2;

	anode = &sv_worldSectors[sv_numworldSectors];
	sv_numworldSectors++;

	if (depth == AREA_DEPTH) {
		anode->axis = -1;
		anode->children[0] = anode->children[1] = NULL;
		return anode;
	}
	
	VectorSubtract (maxs, mins, size);
	if (size[0] > size[1]) {
		anode->axis = 0;
	} else {
		anode->axis = 1;
	}

	anode->dist = 0.5 * (maxs[anode->axis] + mins[anode->axis]);
	VectorCopy (mins, mins1);	
	VectorCopy (mins, mins2);	
	VectorCopy (maxs, maxs1);	
	VectorCopy (maxs, maxs2);	
	
	maxs1[anode->axis] = mins2[anode->axis] = anode->dist;
	
	anode->children[0] = SV_CreateworldSector (depth+1, mins2, maxs2);
	anode->children[1] = SV_CreateworldSector (depth+1, mins1, maxs1);

	return anode;
}

/*
===============
SV_ClearWorld

===============
*/
void SV_ClearWorld( void ) {
	clipHandle_t	h;
	vec3_t			mins, maxs;
	int				i;
	int				num;
	char			name[ 16 ];

	Com_Memset( sv_worldSectors, 0, sizeof(sv_worldSectors) );
	sv_numworldSectors = 0;
	for ( i = 0; i < AREA_NODES; i++ ) {
		sv_worldSectors[i].headAll = -1;
		sv_worldSectors[i].headSolid = -1;
	}
	Com_Memset( sv_sectorEnts, 0, sizeof(sv_sectorEnts) );
	Com_Memset( sv_linkCache, 0, sizeof(sv_linkCache) );
	for ( i = 0; i < MAX_GENTITIES; i++ ) {
		sv_sectorEnts[i].nextAll = -1;
		sv_sectorEnts[i].nextSolid = -1;
		sv_linkCache[i].prevAll = -1;
		sv_linkCache[i].prevSolid = -1;
		sv_linkCache[i].sectorIndex = -1;
		sv.svEntities[i].worldSector = NULL;
		sv.svEntities[i].nextEntityInWorldSector = NULL;
	}

	// get world map bounds
	h = CM_InlineModel( 0 );
	CM_ModelBounds( h, mins, maxs );
	SV_CreateworldSector( 0, mins, maxs );

	// set inline models
	num = CM_NumInlineModels();
	for( i = 1; i < num; i++ )
	{
		Com_sprintf( name, sizeof( name ), "*%i", i );
		SV_ModelIndex( name );
	}
}


/*
===============
SV_UnlinkEntity

===============
*/
void SV_UnlinkEntity( gentity_t *gEnt ) {
	svEntity_t		*ent;
	worldSector_t	*ws;
	int				entnum;
	svSectorEnt_t	*se;
	svLinkCache_t	*cache;

	ent = SV_SvEntityForGentity( gEnt );
	entnum = (int)( ent - sv.svEntities );
	cache = &sv_linkCache[entnum];

	gEnt->r.linked = qfalse;

	ws = ent->worldSector;
	if ( !ws ) {
		cache->valid = qfalse;
		cache->sectorIndex = -1;
		return;		// not linked in anywhere
	}
	ent->worldSector = NULL;
	se = &sv_sectorEnts[entnum];

	if ( cache->prevAll != -1 ) {
		sv_sectorEnts[cache->prevAll].nextAll = se->nextAll;
	} else if ( ws->headAll == entnum ) {
		ws->headAll = se->nextAll;
	}
	if ( se->nextAll != -1 ) {
		sv_linkCache[se->nextAll].prevAll = cache->prevAll;
	}
	se->nextAll = -1;
	cache->prevAll = -1;

	if ( cache->inSolidList ) {
		if ( cache->prevSolid != -1 ) {
			sv_sectorEnts[cache->prevSolid].nextSolid = se->nextSolid;
		} else if ( ws->headSolid == entnum ) {
			ws->headSolid = se->nextSolid;
		}
		if ( se->nextSolid != -1 ) {
			sv_linkCache[se->nextSolid].prevSolid = cache->prevSolid;
		}
		se->nextSolid = -1;
		cache->prevSolid = -1;
		cache->inSolidList = qfalse;
	}

	cache->sectorIndex = -1;
	cache->valid = qfalse;
}


/*
===============
SV_LinkEntity

===============
*/
#define MAX_TOTAL_ENT_LEAFS		128
void SV_LinkEntity( gentity_t *gEnt ) {
	worldSector_t	*node;
	int			leafs[MAX_TOTAL_ENT_LEAFS];
	int			cluster;
	int			num_leafs;
	int			i;
	int			area;
	int			lastLeaf;
	float		*origin;
	svEntity_t	*ent;
	int			entnum;
	svSectorEnt_t	*se;
	svLinkCache_t	*cache;

	ent = SV_SvEntityForGentity( gEnt );
	entnum = (int)( ent - sv.svEntities );
	cache = &sv_linkCache[entnum];

	switch( gEnt->solid )
	{
	case SOLID_TRIGGER:
		gEnt->s.solid = 0;
		break;
	case SOLID_BBOX:
		if( !gEnt->r.contents || ( gEnt->r.contents == CONTENTS_SHOOTONLY ) )
		{
			gEnt->s.solid = 0;
		}
		else
		{
			// encode the size into the entityState_t for client prediction
			gEnt->s.solid = BoundingBoxToInteger( gEnt->r.mins, gEnt->r.maxs );
		}
		break;
	case SOLID_BSP:
		if( gEnt->r.contents == -1 || !( gEnt->r.contents & CONTENTS_SHOOTONLY ) )
		{
			gEnt->s.solid = SOLID_BMODEL;
		}
		else
		{
			gEnt->s.solid = 0;
		}
		break;
	default:
		gEnt->s.solid = gEnt->solid;
		break;

	}

	// get the position
	origin = gEnt->s.origin;

	// set the abs box
	if( gEnt->r.currentAngles[ 0 ] || gEnt->r.currentAngles[ 1 ] || gEnt->r.currentAngles[ 2 ] ) {
		// expand for rotation
		VectorCopy( gEnt->r.mins, gEnt->r.absmin );
		VectorCopy( gEnt->r.maxs, gEnt->r.absmax );
		CalculateRotatedBounds2( gEnt->mat, gEnt->r.absmin, gEnt->r.absmax );
		VectorAdd( origin, gEnt->r.absmin, gEnt->r.absmin );
		VectorAdd( origin, gEnt->r.absmax, gEnt->r.absmax );
	} else {
		// normal
		VectorAdd( origin, gEnt->r.mins, gEnt->r.absmin );
		VectorAdd( origin, gEnt->r.maxs, gEnt->r.absmax );
	}

	// because movement is clipped an epsilon away from an actual edge,
	// we must fully check even when bounding boxes don't quite touch
	gEnt->r.absmin[0] -= 1;
	gEnt->r.absmin[1] -= 1;
	gEnt->r.absmin[2] -= 1;
	gEnt->r.absmax[0] += 1;
	gEnt->r.absmax[1] += 1;
	gEnt->r.absmax[2] += 1;

	// Dirty-check: skip CM_BoxLeafnums + unlink/relink if already linked with identical state
	if ( gEnt->r.linked && ent->worldSector && cache->valid
		&& gEnt->r.absmin[0] == cache->absmin[0]
		&& gEnt->r.absmin[1] == cache->absmin[1]
		&& gEnt->r.absmin[2] == cache->absmin[2]
		&& gEnt->r.absmax[0] == cache->absmax[0]
		&& gEnt->r.absmax[1] == cache->absmax[1]
		&& gEnt->r.absmax[2] == cache->absmax[2]
		&& gEnt->solid == cache->solid
		&& gEnt->r.contents == cache->contents
		&& gEnt->r.bmodel == cache->bmodel
		&& gEnt->s.modelindex == cache->modelindex
		&& gEnt->r.svFlags == cache->svFlags )
	{
		gEnt->r.areanum = ent->areanum;
		gEnt->r.linkcount++;
		return;
	}

	if ( ent->worldSector ) {
		SV_UnlinkEntity( gEnt );	// unlink from old position
	}

	// link to PVS leafs
	ent->numClusters = 0;
	ent->lastCluster = 0;
	ent->areanum = -1;
	ent->areanum2 = -1;

	//get all leafs, including solids
	num_leafs = CM_BoxLeafnums( gEnt->r.absmin, gEnt->r.absmax,
		leafs, MAX_TOTAL_ENT_LEAFS, &lastLeaf );

	// if none of the leafs were inside the map, the
	// entity is outside the world and can be considered unlinked
	if ( !num_leafs ) {
		return;
	}

	// set areas, even from clusters that don't fit in the entity array
	for (i=0 ; i<num_leafs ; i++) {
		area = CM_LeafArea (leafs[i]);
		if (area != -1) {
			// doors may legally straggle two areas,
			// but nothing should evern need more than that
			if (ent->areanum != -1 && ent->areanum != area) {
				if (ent->areanum2 != -1 && ent->areanum2 != area && sv.state == SS_LOADING) {
					Com_DPrintf ("Object %i touching 3 areas at %f %f %f\n",
						gEnt->s.number,
						gEnt->r.absmin[ 0 ], gEnt->r.absmin[ 1 ], gEnt->r.absmin[ 2 ] );
				}
				ent->areanum2 = area;
			} else {
				ent->areanum = area;
			}
		}
	}

	// store the areanum to gentity
	gEnt->r.areanum = ent->areanum;

	// store as many explicit clusters as we can
	ent->numClusters = 0;
	for (i=0 ; i < num_leafs ; i++) {
		cluster = CM_LeafCluster( leafs[i] );
		if ( cluster != -1 ) {
			ent->clusternums[ent->numClusters++] = cluster;
			if ( ent->numClusters == MAX_ENT_CLUSTERS ) {
				break;
			}
		}
	}

	// store off a last cluster if we need to
	if ( i != num_leafs ) {
		ent->lastCluster = CM_LeafCluster( lastLeaf );
	}

	gEnt->r.linkcount++;

	// find the first world sector node that the ent's box crosses
	node = sv_worldSectors;
	while (1)
	{
		if (node->axis == -1)
			break;
		if( gEnt->r.absmin[ node->axis ] > node->dist )
			node = node->children[0];
		else if( gEnt->r.absmax[ node->axis ] < node->dist )
			node = node->children[1];
		else
			break;		// crosses the node
	}
	
	// link it into compact sector lists
	se = &sv_sectorEnts[entnum];
	VectorCopy( gEnt->r.absmin, se->absmin );
	VectorCopy( gEnt->r.absmax, se->absmax );
	se->solid = gEnt->solid;
	se->contents = gEnt->r.contents;

	se->nextAll = node->headAll;
	if ( node->headAll != -1 ) {
		sv_linkCache[node->headAll].prevAll = entnum;
	}
	node->headAll = entnum;
	cache->prevAll = -1;

	if ( gEnt->solid != SOLID_NOT && gEnt->solid != SOLID_TRIGGER ) {
		se->nextSolid = node->headSolid;
		if ( node->headSolid != -1 ) {
			sv_linkCache[node->headSolid].prevSolid = entnum;
		}
		node->headSolid = entnum;
		cache->prevSolid = -1;
		cache->inSolidList = qtrue;
	} else {
		se->nextSolid = -1;
		cache->prevSolid = -1;
		cache->inSolidList = qfalse;
	}

	ent->worldSector = node;
	cache->sectorIndex = (int)( node - sv_worldSectors );
	VectorCopy( gEnt->r.absmin, cache->absmin );
	VectorCopy( gEnt->r.absmax, cache->absmax );
	cache->solid = gEnt->solid;
	cache->contents = gEnt->r.contents;
	cache->bmodel = gEnt->r.bmodel;
	cache->modelindex = gEnt->s.modelindex;
	cache->svFlags = gEnt->r.svFlags;
	cache->valid = qtrue;

	gEnt->r.linked = qtrue;
}

/*
============================================================================

AREA QUERY

Fills in a list of all entities who's absmin / absmax intersects the given
bounds.  This does NOT mean that they actually touch in the case of bmodels.
============================================================================
*/

typedef struct {
	const float	*mins;
	const float	*maxs;
	int			*list;
	int			count, maxcount;
} areaParms_t;


/*
====================
SV_AreaEntities_r

====================
*/
static void SV_AreaEntities_r( worldSector_t *node, areaParms_t *ap ) {
	int				idx;
	worldSector_t	*nodestack[ AREA_DEPTH + 2 ];
	int				iStackPos;
	const float		min0 = ap->mins[ 0 ], min1 = ap->mins[ 1 ], min2 = ap->mins[ 2 ];
	const float		max0 = ap->maxs[ 0 ], max1 = ap->maxs[ 1 ], max2 = ap->maxs[ 2 ];

	iStackPos = 0;

	while( 1 )
	{
		while( 1 )
		{
			for( idx = node->headAll; idx != -1; ) {
				const svSectorEnt_t *se = &sv_sectorEnts[ idx ];
				int nextIdx = se->nextAll;

				if( se->absmin[ 0 ] > max0
					|| se->absmin[ 1 ] > max1
					|| se->absmin[ 2 ] > max2
					|| se->absmax[ 0 ] < min0
					|| se->absmax[ 1 ] < min1
					|| se->absmax[ 2 ] < min2 ) {
					idx = nextIdx;
					continue;
				}

				if( ap->count == ap->maxcount ) {
					Com_Printf( "SV_AreaEntities: MAXCOUNT\n" );
					return;
				}

				ap->list[ ap->count ] = idx;
				ap->count++;
				idx = nextIdx;
			}

			if( node->axis == -1 ) {
				break;		// terminal node
			}

			// recurse down both sides
			if( ap->maxs[ node->axis ] > node->dist ) {
				nodestack[ iStackPos++ ] = node->children[ 0 ];
			}

			if( ap->mins[ node->axis ] < node->dist ) {
				node = node->children[ 1 ];
			} else {
				break;
			}
		}

		if( !iStackPos ) {
			return;
		}

		iStackPos--;

		node = nodestack[ iStackPos ];
	}
}

static void SV_AreaSolidEntities_r( worldSector_t *node, areaParms_t *ap ) {
	int				idx;
	worldSector_t	*nodestack[ AREA_DEPTH + 2 ];
	int				iStackPos;
	const float		min0 = ap->mins[ 0 ], min1 = ap->mins[ 1 ], min2 = ap->mins[ 2 ];
	const float		max0 = ap->maxs[ 0 ], max1 = ap->maxs[ 1 ], max2 = ap->maxs[ 2 ];

	iStackPos = 0;

	while( 1 )
	{
		while( 1 )
		{
			for( idx = node->headSolid; idx != -1; ) {
				const svSectorEnt_t *se = &sv_sectorEnts[ idx ];
				int nextIdx = se->nextSolid;

				if( se->absmin[ 0 ] > max0
					|| se->absmin[ 1 ] > max1
					|| se->absmin[ 2 ] > max2
					|| se->absmax[ 0 ] < min0
					|| se->absmax[ 1 ] < min1
					|| se->absmax[ 2 ] < min2 ) {
					idx = nextIdx;
					continue;
				}

				if( ap->count == ap->maxcount ) {
					Com_Printf( "SV_AreaEntities: MAXCOUNT\n" );
					return;
				}

				ap->list[ ap->count ] = idx;
				ap->count++;
				idx = nextIdx;
			}

			if( node->axis == -1 ) {
				break;		// terminal node
			}

			// recurse down both sides
			if( ap->maxs[ node->axis ] > node->dist ) {
				nodestack[ iStackPos++ ] = node->children[ 0 ];
			}

			if( ap->mins[ node->axis ] < node->dist ) {
				node = node->children[ 1 ];
			} else {
				break;
			}
		}

		if( !iStackPos ) {
			return;
		}

		iStackPos--;

		node = nodestack[ iStackPos ];
	}
}

/*
================
SV_AreaEntities
================
*/
int SV_AreaEntities( const vec3_t mins, const vec3_t maxs, int *entityList, int maxcount ) {
	areaParms_t		ap;

	ap.mins = mins;
	ap.maxs = maxs;
	ap.list = entityList;
	ap.count = 0;
	ap.maxcount = maxcount;

	SV_AreaEntities_r( sv_worldSectors, &ap );

	return ap.count;
}

static int SV_AreaSolidEntities( const vec3_t mins, const vec3_t maxs, int *entityList, int maxcount ) {
	areaParms_t		ap;

	ap.mins = mins;
	ap.maxs = maxs;
	ap.list = entityList;
	ap.count = 0;
	ap.maxcount = maxcount;

	SV_AreaSolidEntities_r( sv_worldSectors, &ap );

	return ap.count;
}

static ID_INLINE void SV_ComputeTraceBounds(
	const vec3_t start,
	const vec3_t end,
	const vec3_t mins,
	const vec3_t maxs,
	const vec3_t impact,
	float fraction,
	qboolean startsolid,
	qboolean allsolid,
	qboolean traceDeep,
	vec3_t boxmins,
	vec3_t boxmaxs )
{
	int i;

	for ( i = 0; i < 3; i++ ) {
		if ( end[i] > start[i] ) {
			boxmins[i] = start[i] + mins[i] - 1.0f;
			boxmaxs[i] = end[i] + maxs[i] + 1.0f;
		} else {
			boxmins[i] = end[i] + mins[i] - 1.0f;
			boxmaxs[i] = start[i] + maxs[i] + 1.0f;
		}
	}

	if ( fraction >= 0.0f && fraction < 1.0f && !startsolid && !allsolid && !traceDeep
		&& isfinite( impact[0] ) && isfinite( impact[1] ) && isfinite( impact[2] ) )
	{
		float hx = ( maxs[0] - mins[0] ) * 0.5f;
		float hy = ( maxs[1] - mins[1] ) * 0.5f;
		float hz = ( maxs[2] - mins[2] ) * 0.5f;
		float radius = sqrtf( hx * hx + hy * hy + hz * hz );

		for ( i = 0; i < 3; i++ ) {
			float center = ( mins[i] + maxs[i] ) * 0.5f;
			float segMin = start[i] < impact[i] ? start[i] : impact[i];
			float segMax = start[i] > impact[i] ? start[i] : impact[i];
			float clampMin = segMin + center - radius - 1.0f;
			float clampMax = segMax + center + radius + 1.0f;

			if ( clampMin > boxmins[i] ) {
				boxmins[i] = clampMin;
			}
			if ( clampMax < boxmaxs[i] ) {
				boxmaxs[i] = clampMax;
			}
		}
	}
}

static qboolean SV_TraceAxialBBox(
	trace_t *out,
	const vec3_t start,
	const vec3_t end,
	const vec3_t mins,
	const vec3_t maxs,
	const gentity_t *touch,
	qboolean cylinder,
	float maxFraction )
{
	vec3_t		offset, symSize[2], start_l, end_l;
	float		enterFrac, leaveFrac;
	qboolean	getout, startout;
	int			clipSide;
	int			a;
	float		sphereRadius = 0.0f;
	float		sphereOffsetZ = 0.0f;
	const float	*bmin = touch->r.mins;
	const float	*bmax = touch->r.maxs;
	const float	*origin = touch->s.origin;

	for ( a = 0; a < 3; a++ ) {
		offset[a] = ( mins[a] + maxs[a] ) * 0.5;
		symSize[0][a] = mins[a] - offset[a];
		symSize[1][a] = maxs[a] - offset[a];
		start_l[a] = start[a] + offset[a] - origin[a];
		end_l[a]   = end[a]   + offset[a] - origin[a];
	}

	// Position test special case (exact parity with CM_BoxTraceLocal -> CM_TestBoxInBrush)
	if ( start_l[0] == end_l[0] && start_l[1] == end_l[1] && start_l[2] == end_l[2] ) {
		if ( start_l[0] + symSize[0][0] > bmax[0]
			|| start_l[1] + symSize[0][1] > bmax[1]
			|| start_l[2] + symSize[0][2] > bmax[2]
			|| start_l[0] + symSize[1][0] < bmin[0]
			|| start_l[1] + symSize[1][1] < bmin[1]
			|| start_l[2] + symSize[1][2] < bmin[2] )
		{
			return qfalse;
		}
		Com_Memset( out, 0, sizeof( *out ) );
		out->startsolid = qtrue;
		out->allsolid = qtrue;
		out->fraction = 0.0f;
		out->location = -1;
		out->contents = touch->r.contents;
		VectorCopy( start, out->endpos );
		return qtrue;
	}

	if ( cylinder ) {
		float halfwidth = symSize[1][0];
		float halfheight = symSize[1][2];
		sphereRadius = ( halfwidth > halfheight ) ? halfheight : halfwidth;
		sphereOffsetZ = fabsf( halfheight - sphereRadius );
	}

	enterFrac = -1.0f;
	leaveFrac = 1.0f;
	getout = qfalse;
	startout = qfalse;
	clipSide = -1;

	// Exact parity with CM_TempBoxModel 6 axial planes + CM_TraceThroughBrush
	for ( a = 0; a < 3; a++ ) {
		int side;
		for ( side = 0; side < 2; side++ ) {
			float dist, d1, d2, f;

			if ( side == 0 ) {
				if ( cylinder ) {
					dist = ( a == 2 ? sphereOffsetZ : 0.0f ) + bmax[a] + sphereRadius;
				} else {
					dist = bmax[a] - symSize[0][a];
				}
				d1 = start_l[a] - dist;
				d2 = end_l[a] - dist;
			} else {
				if ( cylinder ) {
					dist = ( a == 2 ? sphereOffsetZ : 0.0f ) + ( -bmin[a] ) + sphereRadius;
				} else {
					dist = -bmin[a] - ( -symSize[1][a] );
				}
				d1 = -start_l[a] - dist;
				d2 = -end_l[a] - dist;
			}

			if ( d1 <= 0.0f && d2 <= 0.0f ) {
				continue;
			}

			if ( d2 > 0.0f ) {
				getout = qtrue;
			}
			if ( d1 > 0.0f ) {
				startout = qtrue;
				if ( d2 >= SV_SURFACE_CLIP_EPSILON || d2 >= d1 ) {
					return qfalse;
				}
			}

			if ( d1 > d2 ) {
				f = ( d1 - SV_SURFACE_CLIP_EPSILON ) / ( d1 - d2 );
				if ( f < 0.0f ) {
					f = 0.0f;
				}
				if ( f > enterFrac ) {
					enterFrac = f;
					clipSide = ( a << 1 ) | side;
				}
			} else {
				f = ( d1 + SV_SURFACE_CLIP_EPSILON ) / ( d1 - d2 );
				if ( f > 1.0f ) {
					f = 1.0f;
				}
				if ( f < leaveFrac ) {
					leaveFrac = f;
				}
			}
		}
	}

	if ( !startout ) {
		Com_Memset( out, 0, sizeof( *out ) );
		out->startsolid = qtrue;
		out->location = -1;
		if ( !getout ) {
			out->allsolid = qtrue;
			out->fraction = 0.0f;
			VectorCopy( start, out->endpos );
		} else {
			out->fraction = 1.0f;
			VectorCopy( end, out->endpos );
		}
		return qtrue;
	}

	if ( enterFrac <= leaveFrac && enterFrac > -1.0f ) {
		if ( enterFrac < 0.0f ) {
			enterFrac = 0.0f;
		}
		if ( enterFrac >= 1.0f || enterFrac >= maxFraction ) {
			return qfalse;
		}
		Com_Memset( out, 0, sizeof( *out ) );
		out->fraction = enterFrac;
		out->location = -1;
		out->contents = touch->r.contents;
		a = clipSide >> 1;
		if ( ( clipSide & 1 ) == 0 ) {
			out->plane.normal[a] = 1.0f;
			out->plane.dist = bmax[a];
			out->plane.type = (byte)a;
			out->plane.signbits = 0;
		} else {
			out->plane.normal[a] = -1.0f;
			out->plane.dist = -bmin[a];
			out->plane.type = (byte)( 3 + a );
			out->plane.signbits = (byte)( 1 << a );
		}
		out->endpos[0] = start[0] + enterFrac * ( end[0] - start[0] );
		out->endpos[1] = start[1] + enterFrac * ( end[1] - start[1] );
		out->endpos[2] = start[2] + enterFrac * ( end[2] - start[2] );
		return qtrue;
	}

	return qfalse;
}



//===========================================================================


typedef struct {
	vec3_t		boxmins, boxmaxs;// enclose the test object along entire move
	const float	*mins;
	const float *maxs;	// size of the moving object
	const float	*start;
	vec3_t		end;
	trace_t		trace;
	int			passEntityNum;
	int			contentmask;
	qboolean	cylinder;
	qboolean	traceDeep;
} moveclip_t;


/*
====================
SV_ClipToEntity

====================
*/
void SV_ClipToEntity( trace_t *trace, const vec3_t start, const vec3_t mins, const vec3_t maxs, const vec3_t end, int entityNum, int contentmask ) {
	gentity_t		*touch;
	clipHandle_t	clipHandle;

	touch = SV_GentityNum( entityNum );

	Com_Memset(trace, 0, sizeof(trace_t));

	// if it doesn't have any brushes of a type we
	// are looking for, ignore it
	if ( ! ( contentmask & touch->r.contents ) ) {
		trace->fraction = 1.0;
		return;
	}

	// might intersect, so do an exact clip
	clipHandle = SV_ClipHandleForEntity (touch);

	CM_TransformedBoxTrace ( trace, start, end,
		mins, maxs, clipHandle,  contentmask,
		touch->s.origin, touch->r.currentAngles, qfalse );

	if ( trace->fraction < 1 ) {
		trace->entityNum = touch->s.number;
	}
}


/*
====================
SV_ClipMoveToEntities

====================
*/
static void SV_ClipMoveToEntities( moveclip_t *clip ) {
	int			i, num;
	int			touchlist[MAX_GENTITIES];
	gentity_t	*touch;
	int			passOwnerNum;
	trace_t		trace;
	clipHandle_t	clipHandle;
	qboolean	boxShortened = qfalse;

	num = SV_AreaSolidEntities( clip->boxmins, clip->boxmaxs, touchlist, MAX_GENTITIES );

	if ( clip->passEntityNum != ENTITYNUM_NONE ) {
		passOwnerNum = ( SV_GentityNum( clip->passEntityNum ) )->r.ownerNum;
		if ( passOwnerNum == ENTITYNUM_NONE ) {
			passOwnerNum = -1;
		}
	} else {
		passOwnerNum = -1;
	}

	for ( i=0 ; i<num ; i++ ) {
		if ( clip->trace.allsolid ) {
			return;
		}
		if ( boxShortened ) {
			const svSectorEnt_t *se = &sv_sectorEnts[touchlist[i]];
			if ( se->absmin[0] > clip->boxmaxs[0]
				|| se->absmin[1] > clip->boxmaxs[1]
				|| se->absmin[2] > clip->boxmaxs[2]
				|| se->absmax[0] < clip->boxmins[0]
				|| se->absmax[1] < clip->boxmins[1]
				|| se->absmax[2] < clip->boxmins[2] ) {
				continue;
			}
		}
		touch = SV_GentityNum( touchlist[i] );

		// skip non-solids and triggers
		if( touch->solid == SOLID_NOT || touch->solid == SOLID_TRIGGER ) {
			continue;
		}

		// see if we should ignore this entity
		if ( clip->passEntityNum != ENTITYNUM_NONE ) {
			if ( touchlist[i] == clip->passEntityNum ) {
				continue;	// don't clip against the pass entity
			}
			if (touchlist[i] == passOwnerNum) {
				continue; // don't clip against the owner of this entity
			}
			if ( touch->r.ownerNum == clip->passEntityNum ) {
				continue;	// don't clip against own missiles
			}
			if ( touch->r.ownerNum == passOwnerNum ) {
				continue;	// don't clip against other missiles from our owner
			}
		}

		// if it doesn't have any brushes of a type we
		// are looking for, ignore it
		if ( ! ( clip->contentmask & touch->r.contents ) ) {
			continue;
		}

		if( clip->traceDeep && touch->tiki != NULL && touch->tiki->a->bIsCharacter )
		{
			// do an extended trace with an output location
			SV_TraceDeep(
				&trace,
				clip->start,
				clip->end,
				clip->contentmask,
				touch );
		}
		else if ( !( touch->r.bmodel && touch->solid != SOLID_BBOX )
			&& !touch->r.currentAngles[0] && !touch->r.currentAngles[1] && !touch->r.currentAngles[2]
			&& !( touch->r.contents & CONTENTS_FENCE ) )
		{
			if ( !SV_TraceAxialBBox( &trace, clip->start, clip->end, clip->mins, clip->maxs,
				touch, clip->cylinder, clip->trace.fraction ) ) {
				continue;
			}
		}
		else
		{
			// might intersect, so do an exact clip
			clipHandle = SV_ClipHandleForEntity( touch );

			CM_TransformedBoxTrace( &trace, clip->start, clip->end,
				clip->mins, clip->maxs, clipHandle, clip->contentmask,
				touch->s.origin, touch->r.currentAngles, clip->cylinder );
		}

		if ( trace.allsolid ) {
			clip->trace.allsolid = qtrue;
			clip->trace.entityNum = touch->s.number;
			trace.entityNum = touch->s.number;
		} else if ( trace.startsolid ) {
			clip->trace.startsolid = qtrue;
			clip->trace.entityNum = touch->s.number;
			trace.entityNum = touch->s.number;
		}

		if ( trace.fraction < clip->trace.fraction ) {
			qboolean	oldStart;

			// make sure we keep a startsolid from a previous trace
			oldStart = clip->trace.startsolid;

			trace.entityNum = touch->s.number;
			clip->trace = trace;
			clip->trace.startsolid |= oldStart;

			if ( !clip->trace.allsolid && !clip->trace.startsolid && !clip->traceDeep
				&& clip->trace.fraction < 1.0f ) {
				SV_ComputeTraceBounds( clip->start, clip->end, clip->mins, clip->maxs,
					clip->trace.endpos, clip->trace.fraction, qfalse, qfalse, qfalse,
					clip->boxmins, clip->boxmaxs );
				boxShortened = qtrue;
			}
		}
	}
}

/*
====================
SV_ClipSightToEntities
====================
*/
qboolean SV_ClipSightToEntities( moveclip_t *clip, int passEntityNum2 )
{
	int			i, num;
	int			touchlist[ MAX_GENTITIES ];
	gentity_t	*touch;
	int			passOwnerNum;
	int			passOwnerNum2;
	clipHandle_t	clipHandle;

	num = SV_AreaSolidEntities( clip->boxmins, clip->boxmaxs, touchlist, MAX_GENTITIES );

	if( clip->passEntityNum != ENTITYNUM_NONE ) {
		passOwnerNum = ( SV_GentityNum( clip->passEntityNum ) )->r.ownerNum;
		if( passOwnerNum == ENTITYNUM_NONE ) {
			passOwnerNum = -1;
		}
	} else {
		passOwnerNum = -1;
	}

	if( passEntityNum2 != ENTITYNUM_NONE ) {
		passOwnerNum2 = ( SV_GentityNum( passEntityNum2 ) )->r.ownerNum;
		if( passOwnerNum2 == ENTITYNUM_NONE ) {
			passOwnerNum2 = -1;
		}
	} else {
		passOwnerNum2 = -1;
	}

	for( i = 0; i<num; i++ ) {
		touch = SV_GentityNum( touchlist[ i ] );

		// skip non-solids and triggers
		if( touch->solid == SOLID_NOT || touch->solid == SOLID_TRIGGER ) {
			continue;
		}

		// see if we should ignore this entity
		if( clip->passEntityNum != ENTITYNUM_NONE ) {
			if( touchlist[ i ] == clip->passEntityNum ) {
				continue;	// don't clip against the pass entity
			}
			if( touchlist[ i ] == passOwnerNum ) {
				continue;	// don't clip against own missiles
			}
			if( touch->r.ownerNum == clip->passEntityNum ) {
				continue;	// don't clip against the pass entity
			}
			if( touch->r.ownerNum == passOwnerNum ) {
				continue;	// don't clip against other missiles from our owner
			}
		}

		if( passEntityNum2 != ENTITYNUM_NONE ) {
			if( touchlist[ i ] == passEntityNum2 ) {
				continue;	// don't clip against the pass entity
			}
			if( touchlist[ i ] == passOwnerNum2 ) {
				continue;	// don't clip against own missiles
			}
			if( touch->r.ownerNum == passEntityNum2 ) {
				continue;	// don't clip against own missiles
			}
		}

		// if it doesn't have any brushes of a type we
		// are looking for, ignore it
		if( !( clip->contentmask & touch->r.contents ) ) {
			continue;
		}

		// might intersect, so do an exact clip
		clipHandle = SV_ClipHandleForEntity( touch );

		if( !CM_TransformedBoxSightTrace( clip->start, clip->end,
			clip->mins, clip->maxs, clipHandle, clip->contentmask,
			touch->s.origin, touch->r.currentAngles, clip->cylinder ) ) {
			return qfalse;
		}
	}

	return qtrue;
}

/*
==================
SV_SightTraceEntity

Returns false if something was hit.
==================
*/
qboolean SV_SightTraceEntity( gentity_t *touch, const vec3_t start, const vec3_t mins, const vec3_t maxs, const vec3_t end, int contentmask, qboolean cylinder ) {
	clipHandle_t clipHandle = SV_ClipHandleForEntity( touch );
	return CM_TransformedBoxSightTrace( start, end, mins, maxs, clipHandle, contentmask, touch->s.origin, touch->r.currentAngles, cylinder );
}

/*
==================
SV_SightTrace

Returns false if something was hit.
==================
*/
qboolean SV_SightTrace( const vec3_t start, const vec3_t mins, const vec3_t maxs, const vec3_t end, int passEntityNum, int passEntityNum2, int contentmask, qboolean cylinder ) {
	moveclip_t clip;
	int i;

	if( !CM_BoxSightTrace( start, end, mins, maxs, 0, contentmask, cylinder ) ) {
		return qfalse;
	}

	clip.contentmask = contentmask;
	clip.start = start;
	VectorCopy( end, clip.end );
	clip.mins = mins;
	clip.maxs = maxs;
	clip.passEntityNum = passEntityNum;
	clip.cylinder = cylinder;

	// create the bounding box of the entire move
	// we can limit it to the part of the move not
	// already clipped off by the world, which can be
	// a significant savings for line of sight and shot traces
	for( i = 0; i<3; i++ ) {
		if( end[ i ] > start[ i ] ) {
			clip.boxmins[ i ] = clip.start[ i ] + clip.mins[ i ] - 1;
			clip.boxmaxs[ i ] = clip.end[ i ] + clip.maxs[ i ] + 1;
		}
		else {
			clip.boxmins[ i ] = clip.end[ i ] + clip.mins[ i ] - 1;
			clip.boxmaxs[ i ] = clip.start[ i ] + clip.maxs[ i ] + 1;
		}
	}

	// clip to other solid entities
	return SV_ClipSightToEntities( &clip, passEntityNum2 );
}
/*
==================
SV_HitEntity

This functions checks if an entity is inside another entity.
==================
*/
qboolean SV_HitEntity(gentity_t* pEnt, gentity_t* pOther)
{
	clipHandle_t handle = SV_ClipHandleForEntity(pOther);

	return !CM_TransformedBoxSightTrace(
		pEnt->s.origin,
		pEnt->s.origin,
		pEnt->r.mins,
		pEnt->r.maxs,
		handle,
		CONTENTS_SOLID,
		pOther->s.origin,
		pOther->r.currentAngles,
		qfalse
	);
}

/*
==================
SV_Trace

Moves the given mins/maxs volume through the world from start to end.
passEntityNum and entities owned by passEntityNum are explicitly not checked.
==================
*/
void SV_Trace( trace_t *results, const vec3_t start, const vec3_t mins, const vec3_t maxs, const vec3_t end, int passEntityNum, int contentmask, qboolean cylinder, qboolean traceDeep ) {
	moveclip_t	clip;

	Com_Memset ( &clip, 0, sizeof ( moveclip_t ) );

	// clip to world
	CM_BoxTrace( &clip.trace, start, end, mins, maxs, 0, contentmask, cylinder );
	clip.trace.entityNum = clip.trace.fraction != 1.0 ? ENTITYNUM_WORLD : ENTITYNUM_NONE;
	if ( clip.trace.fraction == 0 ) {
		*results = clip.trace;
		return;		// blocked immediately by the world
	}

	clip.contentmask = contentmask;
	clip.start = start;
//	VectorCopy( clip.trace.endpos, clip.end );
	VectorCopy( end, clip.end );
	clip.mins = mins;
	clip.maxs = maxs;
	clip.passEntityNum = passEntityNum;
	clip.cylinder = cylinder;
	clip.traceDeep = traceDeep;

	// create the bounding box of the entire move
	// we can limit it to the part of the move not
	// already clipped off by the world, which can be
	// a significant savings for line of sight and shot traces
	SV_ComputeTraceBounds( start, end, mins, maxs, clip.trace.endpos, clip.trace.fraction,
		clip.trace.startsolid, clip.trace.allsolid, traceDeep, clip.boxmins, clip.boxmaxs );

	// clip to other solid entities
	SV_ClipMoveToEntities( &clip );

	*results = clip.trace;
}

/*
=============
SV_GetShaderPointer
=============
*/
baseshader_t *SV_GetShaderPointer( int iShaderNum )
{
	return CM_ShaderPointer( iShaderNum );
}

/*
=============
SV_PointContents
=============
*/
int SV_PointContents( const vec3_t p, int passEntityNum ) {
	int			touch[MAX_GENTITIES];
	gentity_t	*hit;
	int			i, num;
	int			contents, c2;
	clipHandle_t	clipHandle;
	float		*angles;

	// get base contents from world
	contents = CM_PointContents( p, 0 );

	// or in contents from all the other entities
	num = SV_AreaEntities( p, p, touch, MAX_GENTITIES );

	for ( i=0 ; i<num ; i++ ) {
		if ( touch[i] == passEntityNum ) {
			continue;
		}
		hit = SV_GentityNum( touch[i] );
		// might intersect, so do an exact clip
		clipHandle = SV_ClipHandleForEntity( hit );
		angles = hit->s.angles;
		if ( !hit->r.bmodel ) {
			angles = vec3_origin;	// boxes don't rotate
		}

		c2 = CM_TransformedPointContents (p, clipHandle, hit->s.origin, hit->s.angles);

		contents |= c2;
	}

	return contents;
}


