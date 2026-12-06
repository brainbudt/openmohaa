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
along with Foobar; if not, write to the Free Software
Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA  02110-1301  USA
===========================================================================
*/
#include "tr_local.h"
#ifdef USE_RUST_CORE
#include "mohaa_rust_render.h"
#endif

typedef struct {
	int visCount;
	int viewCount;
	int nocull;
	int drawbrushes;
	int drawterrain;
	int drawstaticdecals;
	int drawstaticmodels;
	int checkFarplane;
	int numDlights;
} worldWalk_t;

static worldWalk_t s_worldWalk;

static ID_INLINE int R_BoxOnPlaneSide( const vec3_t emins, const vec3_t emaxs, const cplane_t *p ) {
	float dist1, dist2;
	int sides;

	if ( p->type < 3 ) {
		if ( p->dist <= emins[p->type] ) {
			return 1;
		}
		if ( p->dist >= emaxs[p->type] ) {
			return 2;
		}
		return 3;
	}

	{
		const int sb = p->signbits;
		const float x1 = (sb & 1) ? emins[0] : emaxs[0];
		const float x2 = (sb & 1) ? emaxs[0] : emins[0];
		const float y1 = (sb & 2) ? emins[1] : emaxs[1];
		const float y2 = (sb & 2) ? emaxs[1] : emins[1];
		const float z1 = (sb & 4) ? emins[2] : emaxs[2];
		const float z2 = (sb & 4) ? emaxs[2] : emins[2];
		dist1 = p->normal[0] * x1 + p->normal[1] * y1 + p->normal[2] * z1;
		dist2 = p->normal[0] * x2 + p->normal[1] * y2 + p->normal[2] * z2;
	}

	sides = 0;
	if ( dist1 >= p->dist ) {
		sides = 1;
	}
	if ( dist2 < p->dist ) {
		sides |= 2;
	}
	return sides;
}



/*
=================
R_CullTriSurf

Returns true if the grid is completely culled away.
Also sets the clipped hint bit in tess
=================
*/
static qboolean	R_CullTriSurf( srfTriangles_t *cv ) {
	int 	boxCull;

	boxCull = R_CullLocalBox( cv->bounds );

	if ( boxCull == CULL_OUT ) {
		return qtrue;
	}
	return qfalse;
}

/*
=================
R_CullGrid

Returns true if the grid is completely culled away.
Also sets the clipped hint bit in tess
=================
*/
static qboolean	R_CullGrid( srfGridMesh_t *cv ) {
	int 	boxCull;
	int 	sphereCull;

	if ( r_nocurves->integer ) {
		return qtrue;
	}

	if (!tr.refdef.render_terrain) {
		return qtrue;
	}

	if ( tr.currentEntityNum != ENTITYNUM_WORLD ) {
		sphereCull = R_CullLocalPointAndRadius( cv->localOrigin, cv->meshRadius );
	} else {
		sphereCull = R_CullPointAndRadius( cv->localOrigin, cv->meshRadius );
	}
	boxCull = CULL_OUT;
	
	// check for trivial reject
	if ( sphereCull == CULL_OUT )
	{
		tr.pc.c_sphere_cull_patch_out++;
		return qtrue;
	}
	// check bounding box if necessary
	else if ( sphereCull == CULL_CLIP )
	{
		tr.pc.c_sphere_cull_patch_clip++;

		boxCull = R_CullLocalBox( cv->meshBounds );

		if ( boxCull == CULL_OUT ) 
		{
			tr.pc.c_box_cull_patch_out++;
			return qtrue;
		}
		else if ( boxCull == CULL_IN )
		{
			tr.pc.c_box_cull_patch_in++;
		}
		else
		{
			tr.pc.c_box_cull_patch_clip++;
		}
	}
	else
	{
		tr.pc.c_sphere_cull_patch_in++;
	}

	return qfalse;
}


/*
================
R_CullSurface

Tries to back face cull surfaces before they are lighted or
added to the sorting list.

This will also allow mirrors on both sides of a model without recursion.
================
*/
static qboolean	R_CullSurface( surfaceType_t *surface, shader_t *shader ) {
	surfaceType_t	surfType;

	if ( r_nocull->integer ) {
		return qfalse;
	}

	surfType = *surface;
	if ( surfType == SF_FACE ) {
		srfSurfaceFace_t *sface;
		float d;

		if ( shader->cullType == CT_TWO_SIDED ) {
			return qfalse;
		}

		// face culling
		if ( !r_facePlaneCull->integer ) {
			return qfalse;
		}

		sface = ( srfSurfaceFace_t * ) surface;
		if ( sface->plane.type < 3 ) {
			d = tr.ori.viewOrigin[sface->plane.type];
		} else {
			d = DotProduct (tr.ori.viewOrigin, sface->plane.normal);
		}

		// don't cull exactly on the plane, because there are levels of rounding
		// through the BSP, ICD, and hardware that may cause pixel gaps if an
		// epsilon isn't allowed here 
		if ( shader->cullType == CT_FRONT_SIDED ) {
			if ( d < sface->plane.dist - 8 ) {
				return qtrue;
			}
		} else {
			if ( d > sface->plane.dist + 8 ) {
				return qtrue;
			}
		}

		return qfalse;
	}

	if ( surfType == SF_GRID ) {
		return R_CullGrid( (srfGridMesh_t *)surface );
	}

	if ( surfType == SF_TRIANGLES ) {
		return R_CullTriSurf( (srfTriangles_t *)surface );
	}

	return qfalse;
}

/*
======================
R_FastDlightFace
======================
*/
static int R_FastDlightFace( srfSurfaceFace_t *face, int dlightBits ) {
	float		d;
	int			i;
	dlight_t	*dl;

	for ( i = 0 ; i < tr.refdef.num_dlights ; i++ ) {
		if ( ! ( dlightBits & ( 1u << i ) ) ) {
			continue;
		}
		dl = &tr.refdef.dlights[i];
		d = DotProduct( dl->transformed, face->plane.normal ) - face->plane.dist;
		if ( d < -dl->radius || d > dl->radius ) {
			// dlight doesn't reach the plane
			dlightBits &= ~( 1u << i );
		}
	}

	if ( !dlightBits ) {
		tr.pc.c_dlightSurfacesCulled++;
	}

	face->dlightBits[ tr.smpFrame ] = dlightBits;
	return dlightBits;
}

/*
======================
R_FastDlightGrid
======================
*/
static int R_FastDlightGrid( srfGridMesh_t *grid, int dlightBits ) {
	int			i;
	dlight_t	*dl;

	for ( i = 0 ; i < tr.refdef.num_dlights ; i++ ) {
		if ( ! ( dlightBits & ( 1u << i ) ) ) {
			continue;
		}
		dl = &tr.refdef.dlights[i];
		if ( dl->origin[0] - dl->radius > grid->meshBounds[1][0]
			|| dl->origin[0] + dl->radius < grid->meshBounds[0][0]
			|| dl->origin[1] - dl->radius > grid->meshBounds[1][1]
			|| dl->origin[1] + dl->radius < grid->meshBounds[0][1]
			|| dl->origin[2] - dl->radius > grid->meshBounds[1][2]
			|| dl->origin[2] + dl->radius < grid->meshBounds[0][2] ) {
			// dlight doesn't reach the bounds
			dlightBits &= ~( 1u << i );
		}
	}

	if ( !dlightBits ) {
		tr.pc.c_dlightSurfacesCulled++;
	}

	grid->dlightBits[ tr.smpFrame ] = dlightBits;
	return dlightBits;
}

/*
======================
R_FastDlightTerrain
======================
*/
static int R_FastDlightTerrain(cTerraPatchUnpacked_t* srf, int dlightBits) {
    dlight_t* dl;
    float* origin;
    int i;

    for (i = 0; i < tr.refdef.num_dlights; i++) {
        dl = &tr.refdef.dlights[i];
        origin = dl->transformed;

        if (srf->x0 - origin[0] > dl->radius
            || srf->x0 - origin[0] < -512.0 - dl->radius
            || srf->y0 - origin[1] > dl->radius
            || srf->y0 - origin[1] < -512.0 - dl->radius
            || srf->z0 - origin[2] > dl->radius
            || srf->z0 - origin[2] < -srf->zmax - dl->radius
            ) {
            // dlight doesn't reach the bounds
            dlightBits &= ~(1u << i);
        }
    }

    if (!dlightBits) {
        tr.pc.c_dlightSurfacesCulled++;
    }

    srf->drawinfo.dlightBits[tr.smpFrame] = dlightBits;
    return dlightBits;
}

/*
======================
R_DlightTrisurf
======================
*/
static int R_DlightTrisurf( srfTriangles_t *surf, int dlightBits ) {
	// FIXME: more dlight culling to trisurfs...
	surf->dlightBits[ tr.smpFrame ] = dlightBits;
	return dlightBits;
#if 0
	int			i;
	dlight_t	*dl;

	for ( i = 0 ; i < tr.refdef.num_dlights ; i++ ) {
		if ( ! ( dlightBits & ( 1u << i ) ) ) {
			continue;
		}
		dl = &tr.refdef.dlights[i];
		if ( dl->origin[0] - dl->radius > grid->meshBounds[1][0]
			|| dl->origin[0] + dl->radius < grid->meshBounds[0][0]
			|| dl->origin[1] - dl->radius > grid->meshBounds[1][1]
			|| dl->origin[1] + dl->radius < grid->meshBounds[0][1]
			|| dl->origin[2] - dl->radius > grid->meshBounds[1][2]
			|| dl->origin[2] + dl->radius < grid->meshBounds[0][2] ) {
			// dlight doesn't reach the bounds
			dlightBits &= ~( 1u << i );
		}
	}

	if ( !dlightBits ) {
		tr.pc.c_dlightSurfacesCulled++;
	}

	grid->dlightBits[ tr.smpFrame ] = dlightBits;
	return dlightBits;
#endif
}

/*
====================
R_DlightSurface

The given surface is going to be drawn, and it touches a leaf
that is touched by one or more dlights, so try to throw out
more dlights if possible.
====================
*/
static int R_DlightSurface( msurface_t *surf, int dlightBits ) {
	int dlightMap;

	dlightMap = 0;

	if ( *surf->data == SF_FACE ) {
		if (!r_fastdlights->integer) {
			if (surf->shader->lightmapIndex >= 0) {
				dlightMap = R_RealDlightFace((srfSurfaceFace_t*)surf->data, dlightBits);
			} else {
				((srfSurfaceFace_t*)surf->data)->dlightMap[tr.smpFrame] = 0;
				dlightMap = 0;
			}
			return dlightMap;
        } else {
			dlightBits = R_FastDlightFace((srfSurfaceFace_t*)surf->data, dlightBits);
		}
	} else if ( *surf->data == SF_GRID ) {
		if (!r_fastdlights->integer) {
			if (surf->shader->lightmapIndex >= 0) {
				dlightMap = R_RealDlightPatch((srfGridMesh_t*)surf->data, dlightBits);
			} else {
				((srfGridMesh_t*)surf->data)->dlightMap[tr.smpFrame] = 0.f;
				dlightMap = 0;
            }
            return dlightMap;
        } else {
            dlightBits = R_FastDlightGrid((srfGridMesh_t*)surf->data, dlightBits);
		}
	} else {
		return dlightMap;
	}

	if (dlightBits) {
		tr.pc.c_dlightSurfaces++;
		return 1;
	}

	return dlightMap;
}

/*
======================
R_DlightTerrain
======================
*/
int R_DlightTerrain(cTerraPatchUnpacked_t* surf, int dlightBits)
{
	int dlightMap;

    dlightMap = 0;

    if (r_fastdlights->integer)
    {
        if (R_FastDlightTerrain(surf, dlightBits)) {
            ++tr.pc.c_dlightSurfaces;
			dlightMap = 1;
        }
    } else if (surf->shader->lightmapIndex < 0) {
        surf->drawinfo.dlightMap[tr.smpFrame] = 0;
    } else {
		dlightMap = R_RealDlightTerrain(surf, dlightBits);
    }

    return dlightMap;
}

/*
======================
R_CheckDlightSurface
======================
*/
static int R_CheckDlightSurface(msurface_t* surf, int dlightBits)
{
    if (dlightBits && surf->frameCount != tr.frameCount)
    {
        surf->frameCount = tr.frameCount;
        return R_DlightSurface(surf, dlightBits);
    }

	if (dlightBits)
	{
		//
		// Added in 2.0
		//  Return the existing dlight map
		if (*surf->data == SF_FACE)
		{
			return ((srfSurfaceFace_t*)surf->data)->dlightMap[tr.smpFrame];
		}
		else if (*surf->data == SF_GRID)
		{
			return ((srfGridMesh_t*)surf->data)->dlightMap[tr.smpFrame];
		}
	}
	else
	{
		if (*surf->data == SF_FACE)
		{
			srfSurfaceFace_t *face = (srfSurfaceFace_t*)surf->data;
			if (face->dlightMap[tr.smpFrame] || face->dlightBits[tr.smpFrame]) {
				face->dlightMap[tr.smpFrame] = 0;
				face->dlightBits[tr.smpFrame] = 0;
			}
		}
		else if (*surf->data == SF_GRID)
		{
			srfGridMesh_t *grid = (srfGridMesh_t*)surf->data;
			if (grid->dlightMap[tr.smpFrame] || grid->dlightBits[tr.smpFrame]) {
				grid->dlightMap[tr.smpFrame] = 0;
				grid->dlightBits[tr.smpFrame] = 0;
			}
		}
	}

    return 0;
}

/*
======================
R_CheckDlightTerrain
======================
*/
int R_CheckDlightTerrain(cTerraPatchUnpacked_t* surf, int dlightBits)
{
	if (surf->frameCount == tr.frameCount) {
		return surf->drawinfo.dlightMap[tr.smpFrame];
	}

	surf->frameCount = tr.frameCount;
	if (dlightBits) {
		return R_DlightTerrain(surf, dlightBits);
	}

	surf->drawinfo.dlightMap[tr.smpFrame] = 0;
	surf->drawinfo.dlightBits[tr.smpFrame] = 0;
	return 0;
}

/*
======================
R_AddWorldSurface
======================
*/
static void R_AddWorldSurface( msurface_t *surf, int dlightBits ) {
	//if ( surf->viewCount == tr.viewCount ) {
	//	return;		// already in this view
	//}

	surf->viewCount = tr.viewCount;
	// FIXME: bmodel fog?

	// try to cull before dlighting or adding
	if ( R_CullSurface( surf->data, surf->shader ) ) {
		return;
	}

	// check for dlighting
	#ifdef USE_RUST_CORE
    if (tr.currentEntityNum == ENTITYNUM_WORLD && tr.refdef.num_dlights) {
        // The sort key is per view, but the backend light data is per SMP frame.
        // Keep previously submitted views valid when a portal revisits a face.
        if (dlightBits && r_fastdlights->integer) {
            if (surf->frameCount == tr.frameCount) {
                if (*surf->data == SF_FACE)
                    dlightBits |= ((srfSurfaceFace_t *)surf->data)->dlightBits[tr.smpFrame];
                else if (*surf->data == SF_GRID)
                    dlightBits |= ((srfGridMesh_t *)surf->data)->dlightBits[tr.smpFrame];
            }
            surf->frameCount = tr.frameCount;
            dlightBits = R_DlightSurface(surf, dlightBits);
        } else if (dlightBits) {
            dlightBits = R_CheckDlightSurface(surf, dlightBits);
        } else if (surf->frameCount != tr.frameCount) {
            R_CheckDlightSurface(surf, 0);
        }
    } else
#endif
    {
        dlightBits = R_CheckDlightSurface(surf, dlightBits);
    }
	if (surf->shader && surf->shader->isPortalSky) {
		// Sky portal
		R_Sky_AddSurf(surf);
		return;
	}

	R_AddDrawSurf( surf->data, surf->shader, dlightBits );
}

/*
=============================================================

	BRUSH MODELS

=============================================================
*/

/*
=================
R_AddBrushModelSurfaces
=================
*/
void R_AddBrushModelSurfaces ( trRefEntity_t *ent ) {
	bmodel_t	*bmodel;
	int			clip;
	model_t		*pModel;
	int			i;

	pModel = R_GetModelByHandle( ent->e.hModel );

	bmodel = pModel->d.bmodel;

	clip = R_CullLocalBox( bmodel->bounds );
	if ( clip == CULL_OUT ) {
		return;
	}
	
	R_DlightBmodel( bmodel );

	for ( i = 0 ; i < bmodel->numSurfaces ; i++ ) {
		R_AddWorldSurface( bmodel->firstSurface + i, tr.currentEntity->needDlights );
	}
}


/*
=============================================================

	WORLD MODEL

=============================================================
*/

void R_GetInlineModelBounds(int iIndex, vec3_t vMins, vec3_t vMaxs)
{
	bmodel_t* bmodel;

	bmodel = &tr.world->bmodels[iIndex];
	VectorCopy(bmodel->bounds[0], vMins);
	VectorCopy(bmodel->bounds[1], vMaxs);
}


/*
================
R_RecursiveWorldNode
================
*/
#ifdef USE_RUST_CORE
static mohaa_render_light worldLights[MAX_DLIGHTS];
#endif
static void R_RecursiveWorldNode( mnode_t *node, int planeBits, int dlightBits ) {

	do {
		// if the node wasn't marked as potentially visible, exit
		if (node->visframe != s_worldWalk.visCount) {
			return;
		}

		// if the bounding volume is outside the frustum, nothing
		// inside can be visible
		if ( planeBits && !s_worldWalk.nocull ) {
			int		r;

			if (planeBits & 1) {
				r = R_BoxOnPlaneSide(node->mins, node->maxs, &tr.viewParms.frustum[0]);
				if (r == 2) {
					return;						// culled
				}
				if (r == 1) {
					planeBits &= ~1;			// all descendants will also be in front
				}
			}

			if (planeBits & 2) {
				r = R_BoxOnPlaneSide(node->mins, node->maxs, &tr.viewParms.frustum[1]);
				if (r == 2) {
					return;						// culled
				}
				if (r == 1) {
					planeBits &= ~2;			// all descendants will also be in front
				}
			}

			if (planeBits & 4) {
				r = R_BoxOnPlaneSide(node->mins, node->maxs, &tr.viewParms.frustum[2]);
				if (r == 2) {
					return;						// culled
				}
				if (r == 1) {
					planeBits &= ~4;			// all descendants will also be in front
				}
			}

			if (planeBits & 8) {
				r = R_BoxOnPlaneSide(node->mins, node->maxs, &tr.viewParms.frustum[3]);
				if (r == 2) {
					return;						// culled
				}
				if (r == 1) {
					planeBits &= ~8;			// all descendants will also be in front
				}
			}

			// Changed in 2.0
			//  Allow culling only if the view is a portal sky
			if ((planeBits & 16) && s_worldWalk.checkFarplane) {
				r = R_BoxOnPlaneSide(node->mins, node->maxs, &tr.viewParms.frustum[4]);
				if (r == 2) {
					return;						// culled
				}
				if (r == 1) {
					planeBits &= ~16;			// all descendants will also be in front
				}
			}

		}

		if ( node->contents != -1 ) {
			break;
		}

		// recurse down the children, front side first
#ifdef USE_RUST_CORE
        uint32_t children[2] = {0, 0};
        if (dlightBits) {
            mohaa_render_light_split(worldLights, s_worldWalk.numDlights, (uint32_t)dlightBits,
                                     node->plane->normal, node->plane->dist, children);
        }
        R_RecursiveWorldNode(node->children[0], planeBits, children[0]);
        dlightBits = children[1];
#else
		R_RecursiveWorldNode (node->children[0], planeBits, dlightBits);
#endif

		// tail recurse
		node = node->children[1];
	} while ( 1 );

	{
		// leaf node, so add mark surfaces
		int			c;
		msurface_t	*surf, **mark;

		tr.pc.c_leafs++;

		// add to z buffer bounds
		if ( node->mins[0] < tr.viewParms.visBounds[0][0] ) {
			tr.viewParms.visBounds[0][0] = node->mins[0];
		}
		if ( node->mins[1] < tr.viewParms.visBounds[0][1] ) {
			tr.viewParms.visBounds[0][1] = node->mins[1];
		}
		if ( node->mins[2] < tr.viewParms.visBounds[0][2] ) {
			tr.viewParms.visBounds[0][2] = node->mins[2];
		}

		if ( node->maxs[0] > tr.viewParms.visBounds[1][0] ) {
			tr.viewParms.visBounds[1][0] = node->maxs[0];
		}
		if ( node->maxs[1] > tr.viewParms.visBounds[1][1] ) {
			tr.viewParms.visBounds[1][1] = node->maxs[1];
		}
		if ( node->maxs[2] > tr.viewParms.visBounds[1][2] ) {
			tr.viewParms.visBounds[1][2] = node->maxs[2];
		}

		tr.portalsky.cntNode = node;

		if (s_worldWalk.drawbrushes) {
			// add the individual surfaces
			mark = node->firstmarksurface;
			c = node->nummarksurfaces;
			while (c--) {
				// the surface may have already been added if it
				// spans multiple leafs
				surf = *mark;
#ifdef USE_RUST_CORE
                if (s_worldWalk.numDlights) {
                    mohaa_render_face_mark(surf - tr.world->surfaces, (uintptr_t)node, (uint32_t)dlightBits);
                } else
#endif
                if (surf->viewCount != s_worldWalk.viewCount) {
					R_AddWorldSurface(surf, dlightBits);
				}
				mark++;
			}
		}

		if (s_worldWalk.drawterrain)
		{
			int i;

			for (i = 0; i < node->numTerraPatches; i++) {
				R_MarkTerrainPatch(tr.world->visTerraPatches[node->firstTerraPatch + i]);
			}
		}

		if (s_worldWalk.drawstaticdecals) {
			if (node->pFirstMarkFragment) {
				R_AddPermanentMarkFragmentSurfaces(node->pFirstMarkFragment, node->iNumMarkFragment);
			}
		}

		if (s_worldWalk.drawstaticmodels && node->numStaticModels > 0) {
			int i;

#ifdef USE_RUST_CORE
			if (node->firstStaticModel >= 0 &&
			    node->firstStaticModel <= tr.world->numVisStaticModels - node->numStaticModels)
#endif
			for (i = 0; i < node->numStaticModels; i++) {
#ifdef USE_RUST_CORE
				mohaa_render_prop_mark(tr.world->visStaticModels[node->firstStaticModel + i] - tr.world->staticModels);
#else
				tr.world->visStaticModels[node->firstStaticModel + i]->visCount = s_worldWalk.visCount;
#endif
			}
		}
	}

}

int R_SphereInLeafs(const vec3_t p, float r, mnode_t** nodes, int nMaxNodes) {
	mnode_t* nodestack[1024];
	int iNodeStackPos;
	mnode_t* pCurNode;
	int nFoundNodes;

	iNodeStackPos = 0;
	pCurNode = tr.world->nodes;
	nFoundNodes = 0;

	while (1)
    {
        cplane_t* plane;
		float d;

		while (pCurNode->contents == -1)
		{
			plane = pCurNode->plane;
			if (plane->type >= PLANE_NON_AXIAL) {
				d = DotProduct(p, plane->normal) - plane->dist;
			} else {
				d = p[plane->type] - plane->dist;
			}

            if (d < r) {
                if (d > -r) {
                    nodestack[iNodeStackPos++] = pCurNode->children[0];
                }
                pCurNode = pCurNode->children[1];
            } else {
                pCurNode = pCurNode->children[0];
			}
		}

		nodes[nFoundNodes++] = pCurNode;
		if (!iNodeStackPos || nFoundNodes == nMaxNodes) {
			break;
		}

		iNodeStackPos--;
        pCurNode = nodestack[iNodeStackPos];
	}

	return nFoundNodes;
}
/*
===============
R_PointInLeaf
===============
*/
mnode_t *R_PointInLeaf( const vec3_t p ) {
	mnode_t		*node;
	float		d;
	cplane_t	*plane;
	
	if ( !tr.world ) {
		ri.Error (ERR_DROP, "R_PointInLeaf: bad model");
	}
	
	node = tr.world->nodes;
	while( 1 ) {
		if (node->contents != -1) {
			break;
		}
		plane = node->plane;
		if (plane->type < 3) {
			d = p[plane->type] - plane->dist;
		} else {
			d = DotProduct (p,plane->normal) - plane->dist;
		}
		if (d > 0) {
			node = node->children[0];
		} else {
			node = node->children[1];
		}
	}
	
	return node;
}

/*
==============
R_ClusterPVS
==============
*/
static const byte *R_ClusterPVS (int cluster) {
	if (!tr.world || !tr.world->vis || cluster < 0 || cluster >= tr.world->numClusters ) {
		return tr.world->novis;
	}

	return tr.world->vis + cluster * tr.world->clusterBytes;
}

/*
=================
R_inPVS
=================
*/
qboolean R_inPVS( const vec3_t p1, const vec3_t p2 ) {
	mnode_t *leaf;
	byte	*vis;

	leaf = R_PointInLeaf( p1 );
	vis = ri.CM_ClusterPVS( leaf->cluster );
	leaf = R_PointInLeaf( p2 );

	if ( !(vis[leaf->cluster>>3] & (1<<(leaf->cluster&7))) ) {
		return qfalse;
	}
	return qtrue;
}

/*
===============
R_MarkLeaves

Mark the leaves and nodes that are in the PVS for the current
cluster
===============
*/
static void R_MarkLeaves (void) {
	const byte	*vis;
	mnode_t	*leaf, *parent;
	int		i;
	int		cluster;

	// lockpvs lets designers walk around to determine the
	// extent of the current pvs
	if ( r_lockpvs->integer ) {
		return;
	}

	// current viewcluster
	leaf = R_PointInLeaf( tr.viewParms.pvsOrigin );
	cluster = leaf->cluster;

	// if the cluster is the same and the area visibility matrix
	// hasn't changed, we don't need to mark everything again

	// if r_showcluster was just turned on, remark everything 
	if ( tr.viewCluster == cluster && !tr.refdef.areamaskModified 
		&& !r_showcluster->modified ) {
		return;
	}

	if ( r_showcluster->modified || r_showcluster->integer ) {
		r_showcluster->modified = qfalse;
		if ( r_showcluster->integer ) {
			ri.Printf( PRINT_ALL, "cluster:%i  area:%i\n", cluster, leaf->area );
		}
	}

	tr.visCount++;
	tr.viewCluster = cluster;

	if ( r_novis->integer || tr.viewCluster == -1 ) {
		for (i=0 ; i<tr.world->numnodes ; i++) {
			if (tr.world->nodes[i].contents != CONTENTS_SOLID) {
				tr.world->nodes[i].visframe = tr.visCount;
			}
		}
		return;
	}

	vis = R_ClusterPVS (tr.viewCluster);
	
	// Only iterate leaves (decision nodes precede numDecisionNodes and have no cluster)
	for (i = tr.world->numDecisionNodes, leaf = tr.world->nodes + tr.world->numDecisionNodes;
		 i < tr.world->numnodes; i++, leaf++) {
		cluster = leaf->cluster;
		if ( cluster < 0 || cluster >= tr.world->numClusters ) {
			continue;
		}

		// check general pvs
		if ( !(vis[cluster>>3] & (1<<(cluster&7))) ) {
			continue;
		}

		// check for door connection
		if ( (tr.refdef.areamask[leaf->area>>3] & (1<<(leaf->area&7)) ) ) {
			continue;		// not visible
		}

		parent = leaf;
		do {
			if (parent->visframe == tr.visCount)
				break;
			parent->visframe = tr.visCount;
			parent = parent->parent;
		} while (parent);
	}
}


/*
=============
R_AddWorldSurfaces
=============
*/
void R_AddWorldSurfaces (void) {
	if (!r_drawworld->integer) {
		return;
	}

	if (tr.refdef.rdflags & RDF_NOWORLDMODEL) {
		return;
	}

	tr.currentEntityNum = ENTITYNUM_WORLD;
	tr.shiftedEntityNum = tr.currentEntityNum << QSORT_ENTITYNUM_SHIFT;

	if (r_drawterrain->integer && tr.refdef.render_terrain && !tr.viewParms.isPortalSky) {
		R_TerrainPrepareFrame();
	}

	// determine which leaves are in the PVS / areamask
	R_MarkLeaves();

	// clear out the visible min/max
	ClearBounds(tr.viewParms.visBounds[0], tr.viewParms.visBounds[1]);

	// perform frustum culling and add all the potentially visible surfaces
	if (tr.refdef.num_dlights > 32) {
		tr.refdef.num_dlights = 32;
	}
	if (tr.refdef.num_dlights > 0) {
		R_TransformDlights(tr.refdef.num_dlights, tr.refdef.dlights, &tr.viewParms.world);
	}

	s_worldWalk.visCount = tr.visCount;
	s_worldWalk.viewCount = tr.viewCount;
	s_worldWalk.nocull = r_nocull->integer;
	s_worldWalk.drawbrushes = r_drawbrushes->integer;
	s_worldWalk.drawterrain = (r_drawterrain->integer && tr.refdef.render_terrain && !tr.viewParms.isPortalSky) ? 1 : 0;
	s_worldWalk.drawstaticdecals = r_drawstaticdecals->integer;
	s_worldWalk.drawstaticmodels = r_drawstaticmodels->integer;
	s_worldWalk.checkFarplane = (tr.viewParms.farplane_cull < FARPLANE_CULL_PORTALSKY || tr.viewParms.isPortalSky) ? 1 : 0;
	s_worldWalk.numDlights = tr.refdef.num_dlights;

#ifdef USE_RUST_CORE
    if (tr.refdef.num_dlights) {
        mohaa_render_faces_prepare((uintptr_t)tr.world->surfaces, sizeof(msurface_t), tr.world->numsurfaces);
    }
    mohaa_render_view_begin();
    for (int i = 0; i < tr.refdef.num_dlights; ++i) {
        VectorCopy(tr.refdef.dlights[i].origin, worldLights[i].origin);
        worldLights[i].radius = tr.refdef.dlights[i].radius;
    }
#endif
	R_RecursiveWorldNode(tr.world->nodes, tr.viewParms.fog.extrafrustums ? 31 : 15, (int)((1ULL << tr.refdef.num_dlights) - 1));
#ifdef USE_RUST_CORE
    if (tr.refdef.num_dlights) {
        size_t count;
        uint32_t atlasMask = r_fastdlights->integer ? 0 : (uint32_t)((1ULL << tr.refdef.num_dlights) - 1);
        const mohaa_render_face *faces = mohaa_render_faces(&count, atlasMask);
        mnode_t *lastNode = tr.portalsky.cntNode;
        for (size_t i = 0; i < count; ++i) {
            tr.portalsky.cntNode = (mnode_t *)faces[i].leaf;
            R_AddWorldSurface(&tr.world->surfaces[faces[i].surface_index], faces[i].mask);
        }
        tr.portalsky.cntNode = lastNode;
    }
#endif

	if (r_drawterrain->integer && tr.refdef.render_terrain && !tr.viewParms.isPortalSky) {
		R_AddTerrainSurfaces();
	}
	if (r_drawstaticmodels->integer) {
		R_AddStaticModelSurfaces();
	}

	if (g_bInfostaticmodels) {
		g_bInfostaticmodels = 0;
		R_PrintInfoStaticModels();
	}

	R_UpdateLevelMarksSystem();
}
