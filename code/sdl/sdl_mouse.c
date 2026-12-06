/*
===========================================================================
Copyright (C) 2025 the OpenMoHAA team

This file is part of OpenMoHAA source code.

OpenMoHAA source code is free software; you can redistribute it
and/or modify it under the terms of the GNU General Public License as
published by the Free Software Foundation; either version 2 of the License,
or (at your option) any later version.

OpenMoHAA source code is distributed in the hope that it will be
useful, but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with OpenMoHAA source code; if not, write to the Free Software
Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA  02110-1301  USA
===========================================================================
*/

#ifdef USE_INTERNAL_SDL_HEADERS
#    include "SDL.h"
#else
#    include <SDL.h>
#endif

#include <limits.h>
#include "../qcommon/qcommon.h"

static SDL_Cursor *cursor = NULL;
// SDL copies the surface pixels into the new cursor. Release the input image
// while its renderer callback is still valid, including on construction failure.
qboolean IN_SetCursorFromImage(const byte *pic, int width, int height, pCursorFree cursorFreeFn) {
    SDL_Cursor *newCursor = NULL;
    SDL_Surface *surface = NULL;
    if (Sys_IsHeadless() || !SDL_WasInit(SDL_INIT_VIDEO)) {
        if (pic && cursorFreeFn) {
            cursorFreeFn((byte *)pic);
        }
        return qfalse;
    }
    if (pic && width > 0 && width <= INT_MAX / 4 && height > 0) {
        surface = SDL_CreateRGBSurfaceWithFormatFrom((void *)pic, width, height, 32,
            4 * width, SDL_PIXELFORMAT_ABGR8888);
    }
    if (surface) {
        newCursor = SDL_CreateColorCursor(surface, 0, 0);
        SDL_FreeSurface(surface);
    }
    if (pic && cursorFreeFn) {
        cursorFreeFn((byte *)pic);
    }
    if (!newCursor) {
        return qfalse;
    }
    IN_FreeCursor();
    SDL_SetCursor(newCursor);
    cursor = newCursor;
    return qtrue;
}

void IN_FreeCursor(void) {
    if (cursor) {
        SDL_FreeCursor(cursor);
        cursor = NULL;
    }
}

qboolean IN_IsCursorActive(void)
{
    if (Sys_IsHeadless() || !SDL_WasInit(SDL_INIT_VIDEO)) {
        return qfalse;
    }
    return SDL_GetRelativeMouseMode() == SDL_TRUE;
}
