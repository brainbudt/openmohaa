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
//
// bg_misc.c -- both games misc functions, all completely stateless

#include "../qcommon/q_shared.h"
#include "bg_public.h"

/*
================
BG_EvaluateTrajectoryDelta
For determining velocity at a given time
================
*/
void BG_EvaluateTrajectoryDelta(const trajectory_t *tr, int atTime, vec3_t result) {}

/*
========================
BG_TouchJumpPad
========================
*/
void BG_TouchJumpPad(playerState_t *ps, entityState_t *jumppad) {}

/*
========================
BG_PlayerStateToEntityState

This is done after each set of usercmd_t on the server,
and after local prediction on the client
========================
*/
void BG_PlayerStateToEntityState(playerState_t *ps, entityState_t *s, qboolean snap)
{
    if (ps->pm_type == PM_NOCLIP) {
        s->eType = 0; //ET_INVISIBLE;
        //} else if ( ps->stats[STAT_HEALTH] <= GIB_HEALTH ) {
        //	s->eType = 0;//ET_INVISIBLE;
    } else {
        s->eType = ET_PLAYER;
    }

    s->number = ps->clientNum;

    VectorCopy(ps->origin, s->origin);
    if (snap) {
        SnapVector(s->origin);
    }
    // set the trDelta for flag direction
    VectorCopy(ps->velocity, s->pos.trDelta);

    VectorCopy(ps->viewangles, s->angles);
    if (snap) {
        SnapVector(s->angles);
    }

    //s->angles2[YAW] = ps->movementDir;
    s->clientNum = ps->clientNum; // ET_PLAYER looks here instead of at number
                                  // so corpses can also reference the proper config
    //s->eFlags = ps->eFlags;
    //if ( ps->stats[STAT_HEALTH] <= 0 ) {
    //	s->eFlags |= EF_DEAD;
    //} else {
    //	s->eFlags &= ~EF_DEAD;
    //}

    s->groundEntityNum = ps->groundEntityNum;
}

/*
========================
BG_PlayerStateToEntityStateExtraPolate

This is done after each set of usercmd_t on the server,
and after local prediction on the client
========================
*/
void BG_PlayerStateToEntityStateExtraPolate(playerState_t *ps, entityState_t *s, int time, qboolean snap)
{
    if (ps->pm_type == PM_NOCLIP) {
        s->eType = 0; //ET_INVISIBLE;
        //} else if ( ps->stats[STAT_HEALTH] <= GIB_HEALTH ) {
        //	s->eType = 0;//ET_INVISIBLE;
    } else {
        s->eType = ET_PLAYER;
    }

    s->number = ps->clientNum;

    VectorCopy(ps->origin, s->origin);
    if (snap) {
        SnapVector(s->origin);
    }
    // set the trDelta for flag direction and linear prediction
    VectorCopy(ps->velocity, s->pos.trDelta);
    // set the time for linear prediction
    s->pos.trTime = time;

    VectorCopy(ps->viewangles, s->angles);
    if (snap) {
        SnapVector(s->angles);
    }
    s->clientNum = ps->clientNum; // ET_PLAYER looks here instead of at number
                                  // so corpses can also reference the proper config

    s->groundEntityNum = ps->groundEntityNum;
}

/*
========================
BG_MapCGMToProtocol

This is done after each set of usercmd_t on the server,
and after local prediction on the client
========================
*/
int BG_MapCGMToProtocol(int protocol, int messageNumber)
{
    int newMessageNumber = messageNumber;

    if (protocol >= PROTOCOL_MOHTA_MIN) {
        // no need translation
        return messageNumber;
    }

    if (messageNumber > 40) {
        // unsupported...
        return messageNumber;
    }

    if (messageNumber >= 17) {
        return messageNumber - 3;
    }

    if (messageNumber == 15 || messageNumber == 16) {
        // return explosion effect number 2
        return 14;
    }

    if (messageNumber > 10) {
        return messageNumber - 1;
    }

    return newMessageNumber;
}