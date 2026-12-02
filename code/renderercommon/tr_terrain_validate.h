#pragma once

// Validate both chains before the native path writes to the tessellation batch.
// On return the draw loop overwrites iVertArray with the final batch indices.
static qboolean RB_ValidateTerrainPatch(const srfTerrain_t *patch)
{
    terraInt slots[SHADER_MAX_VERTEXES];
    terraInt slot = patch->iVertHead;
    for (int i = 0; i < patch->nVerts; ++i) {
        if (!slot || slot >= g_nVerts) {
            return qfalse;
        }
        slots[i] = slot;
        g_pVert[slot].iVertArray = i;
        slot = g_pVert[slot].iNext;
    }
    if (slot) {
        return qfalse;
    }

    slot = patch->iTriHead;
    for (int i = 0; i < patch->nTris; ++i) {
        if (!slot || slot >= g_nTris) {
            return qfalse;
        }
        const terraTri_t *tri = &g_pTris[slot];
        for (int j = 0; j < 3; ++j) {
            terraInt point = tri->iPt[j];
            if (!point || point >= g_nVerts) {
                return qfalse;
            }
            terraInt local = g_pVert[point].iVertArray;
            if (local >= patch->nVerts || slots[local] != point) {
                return qfalse;
            }
        }
        slot = tri->iNext;
    }
    return slot == 0 ? qtrue : qfalse;
}
