/*
===========================================================================
Copyright (C) 2024 the OpenMoHAA team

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

// skeletor_loadanimation.cpp : Responsible of loading animations

#include <atomic>
#include <climits>
#include <cstddef>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <string>
#include <vector>
#ifdef _WIN32
#include <process.h>
#else
#include <unistd.h>
#endif
#include "q_shared.h"
#include "qcommon.h"
#include "skeletor.h"

qboolean Compress(skelAnimGameFrame_t *current, skelAnimGameFrame_t *last, int channelIndex, int numChannels)
{
    float tolerance;
    float difference;
    int   i;

    // high-end PC don't need to compress...
    return false;

    for (i = 0; i < numChannels; i++) {
        tolerance = current->pChannels[channelIndex][i];
        if (tolerance > -0.000001 && tolerance < 0.000001) {
            current->pChannels[channelIndex][i] = 0.0f;
        }
    }

    if (last) {
        for (i = 0; i < numChannels; i++) {
            difference = last->pChannels[channelIndex][i] - current->pChannels[channelIndex][i];
            if (difference < -0.001f || difference >= 0.001f) {
                return false;
            }
        }
    }

    return true;
}

skelAnimDataGameHeader_t *EncodeFrames(
    skelAnimDataGameHeader_t *enAnim,
    skelAnimGameFrame_t      *m_frame,
    qboolean                  bLog,
    skelChannelList_c        *channelList,
    ChannelNameTable         *channelNames
)
{
    int                  endFrameCap;
    skanChannelHdr      *pChannel;
    int                  i, j;
    int                  frameCnt;
    skelAnimGameFrame_t *pCurrFrame;
    skelAnimGameFrame_t *pLastFrame;
    skanGameFrame       *pFrame;
    size_t               frameSize;
    int                  indexLastFrameAdded;
    channelType_t        channelType;

    pChannel    = enAnim->ary_channels;
    endFrameCap = enAnim->numFrames - 2;

    for (i = 0; i < enAnim->nTotalChannels; i++, pChannel++) {
        pLastFrame = NULL;
        pCurrFrame = m_frame;

        channelType = GetBoneChannelType(enAnim->channelList.ChannelName(channelNames, i));
        switch (channelType) {
        case CHANNEL_ROTATION:
            frameSize = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec4_t));
            frameCnt  = 0;
            for (j = 0; j < enAnim->numFrames; j++) {
                if (!Compress(pCurrFrame, pLastFrame, i, 4) || j >= endFrameCap) {
                    frameCnt++;
                    pLastFrame = pCurrFrame;
                }

                pCurrFrame++;
            }

            pChannel->ary_frames       = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->nFramesInChannel = frameCnt;
            enAnim->nBytesUsed += frameSize * frameCnt;

            pLastFrame          = NULL;
            indexLastFrameAdded = 0;

            pCurrFrame = m_frame;
            pFrame     = pChannel->ary_frames;

            for (j = 0; j < enAnim->numFrames; j++) {
                if (!Compress(pCurrFrame, pLastFrame, i, 4) || j >= endFrameCap) {
                    pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                    pFrame->nFrameNum       = j;
                    pFrame->nPrevFrameIndex = indexLastFrameAdded;

                    if (j > 0) {
                        indexLastFrameAdded++;
                    }

                    pFrame->pChannelData[0] = pCurrFrame->pChannels[i][0];
                    pFrame->pChannelData[1] = pCurrFrame->pChannels[i][1];
                    pFrame->pChannelData[2] = pCurrFrame->pChannels[i][2];
                    pFrame->pChannelData[3] = pCurrFrame->pChannels[i][3];

                    pLastFrame = pCurrFrame;
                }

                pCurrFrame++;
            }
            break;
        case CHANNEL_POSITION:
            frameSize = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec3_t));
            frameCnt  = 0;
            for (j = 0; j < enAnim->numFrames; j++) {
                if (!Compress(pCurrFrame, pLastFrame, i, 3) || j >= endFrameCap) {
                    frameCnt++;
                    pLastFrame = pCurrFrame;
                }

                pCurrFrame++;
            }

            pChannel->ary_frames       = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->nFramesInChannel = frameCnt;
            enAnim->nBytesUsed += frameSize * frameCnt;

            pLastFrame          = NULL;
            indexLastFrameAdded = 0;

            pCurrFrame = m_frame;
            pFrame     = pChannel->ary_frames;

            for (j = 0; j < enAnim->numFrames; j++) {
                if (!Compress(pCurrFrame, pLastFrame, i, 1) || j >= endFrameCap) {
                    pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                    pFrame->nFrameNum       = j;
                    pFrame->nPrevFrameIndex = indexLastFrameAdded;

                    if (j > 0) {
                        indexLastFrameAdded++;
                    }

                    pFrame->pChannelData[0] = pCurrFrame->pChannels[i][0];
                    pFrame->pChannelData[1] = pCurrFrame->pChannels[i][1];
                    pFrame->pChannelData[2] = pCurrFrame->pChannels[i][2];

                    pLastFrame = pCurrFrame;
                }

                pCurrFrame++;
            }
            break;
        case CHANNEL_NONE:
            pChannel->ary_frames       = NULL;
            pChannel->nFramesInChannel = 0;
            break;
        case CHANNEL_VALUE:
        default:
            frameSize = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(float));
            frameCnt  = 0;
            for (j = 0; j < enAnim->numFrames; j++) {
                if (!Compress(pCurrFrame, pLastFrame, i, 1) || j >= endFrameCap) {
                    frameCnt++;
                    pLastFrame = pCurrFrame;
                }

                pCurrFrame++;
            }

            pChannel->ary_frames       = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->nFramesInChannel = frameCnt;
            enAnim->nBytesUsed += frameSize * frameCnt;

            pLastFrame          = NULL;
            indexLastFrameAdded = 0;

            pCurrFrame = m_frame;
            pFrame     = pChannel->ary_frames;

            for (j = 0; j < enAnim->numFrames; j++) {
                if (!Compress(pCurrFrame, pLastFrame, i, 3) || j >= endFrameCap) {
                    pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                    pFrame->nFrameNum       = j;
                    pFrame->nPrevFrameIndex = indexLastFrameAdded;

                    if (j > 0) {
                        indexLastFrameAdded++;
                    }

                    pFrame->pChannelData[0] = pCurrFrame->pChannels[i][0];

                    pLastFrame = pCurrFrame;
                }

                pCurrFrame++;
            }
            break;
        }
    }

    return enAnim;
}

skelAnimDataGameHeader_t *
skeletor_c::ConvertSkelFileToGame(skelAnimDataFileHeader_t *pHeader, int iBuffLength, const char *path)
{
    int                       i, j;
    skelAnimFileFrame_t      *pFileFrame;
    skelAnimGameFrame_t      *pGameFrame;
    skelChannelName_t        *pChannelNames;
    skelAnimDataGameHeader_t *enAnim;
    skelAnimGameFrame_t      *oldFrame;
    skelAnimGameFrame_t      *newFrame;
    int                       channelIndex;

    static_assert(sizeof(skelAnimDataFileHeader_t) == 96, "Skeletor anim header size doesn't match!");
    static_assert(sizeof(skelAnimFileFrame_t) == 48, "Skeletor anim file frame size doesn't match!");

    if (pHeader->numFrames <= 0) {
        return NULL;
    }

    pGameFrame = new skelAnimGameFrame_t[pHeader->numFrames];
    pFileFrame = pHeader->frame;
    newFrame   = pGameFrame;

    for (i = 0; i < pHeader->numFrames; i++) {
        vec4_t *pChannels;

        newFrame->bounds[0][0] = LittleFloat(pFileFrame->bounds[0][0]);
        newFrame->bounds[0][1] = LittleFloat(pFileFrame->bounds[0][1]);
        newFrame->bounds[0][2] = LittleFloat(pFileFrame->bounds[0][2]);
        newFrame->bounds[1][0] = LittleFloat(pFileFrame->bounds[1][0]);
        newFrame->bounds[1][1] = LittleFloat(pFileFrame->bounds[1][1]);
        newFrame->bounds[1][2] = LittleFloat(pFileFrame->bounds[1][2]);
        newFrame->radius       = LittleFloat(pFileFrame->radius);
        newFrame->delta[0]     = LittleFloat(pFileFrame->delta[0]);
        newFrame->delta[1]     = LittleFloat(pFileFrame->delta[1]);
        newFrame->delta[2]     = LittleFloat(pFileFrame->delta[2]);
        newFrame->angleDelta   = LittleFloat(pFileFrame->angleDelta);
        //
        // Load channels
        //
        newFrame->pChannels = new vec4_t[pHeader->numChannels];
        pChannels =
            (vec4_t *)((byte *)pHeader
                       + (sizeof(skelAnimDataFileHeader_t) + sizeof(skelAnimFileFrame_t) * (pHeader->numFrames - 1)
                          + sizeof(vec4_t) * pHeader->numChannels * i));
        for (j = 0; j < pHeader->numChannels; j++) {
            newFrame->pChannels[j][0] = LittleFloat(pChannels[j][0]);
            newFrame->pChannels[j][1] = LittleFloat(pChannels[j][1]);
            newFrame->pChannels[j][2] = LittleFloat(pChannels[j][2]);
            newFrame->pChannels[j][3] = LittleFloat(pChannels[j][3]);
        }

        AddToBounds(newFrame->bounds, pFileFrame->bounds);

        pFileFrame++;
        newFrame++;
    }

    enAnim                  = skelAnimDataGameHeader_t::AllocRLEChannelData(pHeader->numChannels);
    enAnim->flags           = pHeader->flags;
    enAnim->frameTime       = pHeader->frameTime;
    enAnim->totalDelta      = pHeader->totalDelta;
    enAnim->totalAngleDelta = pHeader->totalAngleDelta;
    enAnim->numFrames       = pHeader->numFrames;
    enAnim->nTotalChannels  = pHeader->numChannels;
    ClearBounds(enAnim->bounds[0], enAnim->bounds[1]);
    enAnim->m_frame = (skelAnimGameFrame_t *)Skel_Alloc(pHeader->numFrames * sizeof(skelAnimGameFrame_t));

    oldFrame = pGameFrame;
    newFrame = enAnim->m_frame;

    for (i = 0; i < pHeader->numFrames; i++) {
        newFrame->bounds[0]  = oldFrame->bounds[0];
        newFrame->bounds[1]  = oldFrame->bounds[1];
        newFrame->radius     = oldFrame->radius;
        newFrame->delta      = oldFrame->delta;
        newFrame->angleDelta = oldFrame->angleDelta;
        newFrame->pChannels  = NULL;
        AddToBounds(enAnim->bounds, oldFrame->bounds);

        oldFrame++;
        newFrame++;
    }

    enAnim->channelList.ZeroChannels();

    pChannelNames = (skelChannelName_t *)((char *)pHeader + pHeader->ofsChannelNames);

    for (i = 0; i < pHeader->numChannels; i++) {
        channelIndex = m_channelNames.RegisterChannel(*pChannelNames);
        enAnim->channelList.AddChannel(channelIndex);
        pChannelNames++;
    }

    enAnim->channelList.PackChannels();
    EncodeFrames(enAnim, pGameFrame, qfalse, &enAnim->channelList, &m_channelNames);

    if (enAnim->channelList.HasChannel(&m_channelNames, "Bip01 pos")
        && enAnim->channelList.HasChannel(&m_channelNames, "Bip01 R Foot pos")
        && enAnim->channelList.HasChannel(&m_channelNames, "Bip01 L Foot pos")) {
        enAnim->bHasDelta = true;
    } else {
        enAnim->bHasDelta = false;
    }

    if (enAnim->channelList.HasChannel(&m_channelNames, "Bip01 Spine rot")
        && enAnim->channelList.HasChannel(&m_channelNames, "Bip01 Spine1 rot")) {
        enAnim->bHasUpper = true;
    } else {
        enAnim->bHasUpper = false;
    }

    if (enAnim->channelList.HasChannel(&m_channelNames, "VISEME_Bump")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Cage_")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Earth")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Fave")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_If")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_New")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Ox")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Roar")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Size")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Though")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Told")
        || enAnim->channelList.HasChannel(&m_channelNames, "VISME_Wet")
        || enAnim->channelList.HasChannel(&m_channelNames, "BROW_frown")
        || enAnim->channelList.HasChannel(&m_channelNames, "BROW_R_lift")
        || enAnim->channelList.HasChannel(&m_channelNames, "BROW_lift")
        || enAnim->channelList.HasChannel(&m_channelNames, "BROW_worry")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYE_blink")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_Excited__")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_L_squint")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_narrow__")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_down")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_left")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_right")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_smile")
        || enAnim->channelList.HasChannel(&m_channelNames, "EYES_up__")
        || enAnim->channelList.HasChannel(&m_channelNames, "JAW_open-closed")
        || enAnim->channelList.HasChannel(&m_channelNames, "JAW_open-open")
        || enAnim->channelList.HasChannel(&m_channelNames, "LIPS_compressed")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_L_smile_closed")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_L_smile_open")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_L_snarl_closed_")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_L_snarl_open")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_grimace")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_smile_closed")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_smile_open")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_Snarl_closed")
        || enAnim->channelList.HasChannel(&m_channelNames, "MOUTH_Snarl_open")) {
        enAnim->bHasMorph = true;
    } else {
        enAnim->bHasMorph = false;
    }

    for (i = 0; i < pHeader->numFrames; i++) {
        if (pGameFrame[i].pChannels) {
            delete[] pGameFrame[i].pChannels;
        }
    }

    delete[] pGameFrame;
    return enAnim;
}

void WriteEncodedFrames(msg_t *msg, skelAnimDataGameHeader_t *enAnim)
{
    skanChannelHdr *pChannel;
    skanGameFrame  *pFrame;
    int             i, j;

    MSG_WriteLong(msg, enAnim->numFrames);
    MSG_WriteShort(msg, enAnim->nTotalChannels);

    for (i = 0; i < enAnim->nTotalChannels; i++) {
        pChannel = &enAnim->ary_channels[i];
        MSG_WriteShort(msg, pChannel->nFramesInChannel);

        for (j = 0; j < pChannel->nFramesInChannel; j++) {
            vec4_t channelData;

            pFrame = &pChannel->ary_frames[i];
            MSG_WriteShort(msg, pFrame->nFrameNum);
            MSG_WriteShort(msg, pFrame->nPrevFrameIndex);

            channelData[0] = LittleFloat(pFrame->pChannelData[0]);
            channelData[1] = LittleFloat(pFrame->pChannelData[1]);
            channelData[2] = LittleFloat(pFrame->pChannelData[2]);
            channelData[3] = LittleFloat(pFrame->pChannelData[3]);
            MSG_WriteData(msg, channelData, sizeof(vec4_t));
        }
    }

    MSG_WriteLong(msg, enAnim->nBytesUsed);
}

void skeletor_c::SaveProcessedAnim(
    skelAnimDataGameHeader_t *enAnim, const char *path, skelAnimDataFileHeader_t *pHeader
)
{
    /*
	int i;
	skelChannelName_t *pChannelNames;
	msg_t msg;
	skelAnimGameFrame_t *newFrame;
	char npath[ 128 ];
	unsigned char buf[ 2000000 ];

	// FIXME:
	// Write animation
*/
}

void ReadEncodedFrames(msg_t *msg, skelAnimDataGameHeader_t *enAnim)
{
    skanChannelHdr *pChannel;
    skanGameFrame  *pFrame;
    size_t          frameSize;
    int             frameCnt;
    int             i, j;
    channelType_t   channelType;
    vec4_t          channelData;

    for (i = 0; i < enAnim->nTotalChannels; i++) {
        pChannel = &enAnim->ary_channels[i];

        channelType = GetBoneChannelType(enAnim->channelList.ChannelName(&skeletor_c::m_channelNames, i));
        frameCnt    = MSG_ReadShort(msg);

        switch (channelType) {
        case CHANNEL_ROTATION:
            frameSize = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec4_t));

            pFrame                     = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->ary_frames       = pFrame;
            pChannel->nFramesInChannel = frameCnt;

            for (j = 0; j < frameCnt; j++) {
                pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                pFrame->nFrameNum       = MSG_ReadShort(msg);
                pFrame->nPrevFrameIndex = MSG_ReadShort(msg);
                MSG_ReadData(msg, channelData, sizeof(vec4_t));

                pFrame->pChannelData[0] = LittleFloat(channelData[0]);
                pFrame->pChannelData[1] = LittleFloat(channelData[1]);
                pFrame->pChannelData[2] = LittleFloat(channelData[2]);
                pFrame->pChannelData[3] = LittleFloat(channelData[3]);
            }
            break;
        case CHANNEL_POSITION:
            frameSize = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec3_t));

            pFrame                     = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->ary_frames       = pFrame;
            pChannel->nFramesInChannel = frameCnt;

            for (j = 0; j < frameCnt; j++) {
                pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                pFrame->nFrameNum       = MSG_ReadShort(msg);
                pFrame->nPrevFrameIndex = MSG_ReadShort(msg);
                MSG_ReadData(msg, channelData, sizeof(vec4_t));

                pFrame->pChannelData[0] = LittleFloat(channelData[0]);
                pFrame->pChannelData[1] = LittleFloat(channelData[1]);
                pFrame->pChannelData[2] = LittleFloat(channelData[2]);
            }
            break;
        case CHANNEL_NONE:
            pChannel->ary_frames       = NULL;
            pChannel->nFramesInChannel = 0;

            for (j = 0; j < frameCnt; j++) {
                MSG_ReadShort(msg);
                MSG_ReadShort(msg);
                MSG_ReadData(msg, channelData, sizeof(vec4_t));
            }
            break;
        case CHANNEL_VALUE:
        default:
            frameSize = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(float));

            pFrame                     = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->ary_frames       = pFrame;
            pChannel->nFramesInChannel = frameCnt;

            for (j = 0; j < frameCnt; j++) {
                pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                pFrame->nFrameNum       = MSG_ReadShort(msg);
                pFrame->nPrevFrameIndex = MSG_ReadShort(msg);
                MSG_ReadData(msg, channelData, sizeof(vec4_t));

                pFrame->pChannelData[0] = LittleFloat(channelData[0]);
            }
            break;
        }
    }

    enAnim->nBytesUsed = MSG_ReadLong(msg);
}

void ReadEncodedFramesEx(msg_t *msg, skelAnimDataGameHeader_t *enAnim)
{
    skanChannelHdr *pChannel;
    skanGameFrame  *pFrame;
    size_t          frameSize;
    int             frameCnt;
    int             i, j;
    const char     *name;
    channelType_t   type;

    for (i = 0; i < enAnim->nTotalChannels; i++) {
        pChannel = &enAnim->ary_channels[i];

        name     = enAnim->channelList.ChannelName(&skeletor_c::m_channelNames, i);
        type     = GetBoneChannelType(name);
        frameCnt = MSG_ReadShort(msg);

        switch (type) {
        //
        // 4 channels (Quat)
        //
        case CHANNEL_ROTATION:
            frameSize                  = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec4_t));
            pFrame                     = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->ary_frames       = pFrame;
            pChannel->nFramesInChannel = frameCnt;

            for (j = 0; j < pChannel->nFramesInChannel; j++) {
                pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                pFrame->nFrameNum       = MSG_ReadShort(msg);
                pFrame->nPrevFrameIndex = MSG_ReadShort(msg);
                pFrame->pChannelData[0] = MSG_ReadFloat(msg);
                pFrame->pChannelData[1] = MSG_ReadFloat(msg);
                pFrame->pChannelData[2] = MSG_ReadFloat(msg);
                pFrame->pChannelData[3] = MSG_ReadFloat(msg);
            }
            break;
        //
        // 3 channels (Position)
        //
        case CHANNEL_POSITION:
            frameSize                  = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec3_t));
            pFrame                     = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->ary_frames       = pFrame;
            pChannel->nFramesInChannel = frameCnt;

            for (j = 0; j < pChannel->nFramesInChannel; j++) {
                pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                pFrame->nFrameNum       = MSG_ReadShort(msg);
                pFrame->nPrevFrameIndex = MSG_ReadShort(msg);
                pFrame->pChannelData[0] = MSG_ReadFloat(msg);
                pFrame->pChannelData[1] = MSG_ReadFloat(msg);
                pFrame->pChannelData[2] = MSG_ReadFloat(msg);
            }
            break;
        //
        // 1 channel (frame)
        //
        case CHANNEL_VALUE:
            frameSize            = (sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(float) * 1);
            pFrame               = (skanGameFrame *)Skel_Alloc(frameSize * frameCnt);
            pChannel->ary_frames = pFrame;
            pChannel->nFramesInChannel = frameCnt;

            for (j = 0; j < pChannel->nFramesInChannel; j++) {
                pFrame                  = (skanGameFrame *)((byte *)pChannel->ary_frames + j * frameSize);
                pFrame->nFrameNum       = MSG_ReadShort(msg);
                pFrame->nPrevFrameIndex = MSG_ReadShort(msg);
                pFrame->pChannelData[0] = MSG_ReadFloat(msg);
            }
            break;
        case CHANNEL_NONE:
            pChannel->ary_frames       = NULL;
            pChannel->nFramesInChannel = 0;
            break;
        }
    }
}

skelAnimDataGameHeader_t *skeletor_c::LoadProcessedAnim(const char *path, void *buffer, int len, const char *name)
{
    skelAnimDataGameHeader_t *enAnim;
    int                       i, j;
    msg_t                     msg;
    msg_t                     msgForAnim;
    int                       numChannels;
    skelAnimGameFrame_t      *newFrame;

    MSG_Init(&msg, (byte *)buffer, len);
    msg.cursize = len;
    MSG_BeginReading(&msg);

    numChannels             = MSG_ReadLong(&msg);
    enAnim                  = skelAnimDataGameHeader_t::AllocRLEChannelData(numChannels);
    enAnim->flags           = MSG_ReadLong(&msg);
    enAnim->frameTime       = MSG_ReadFloat(&msg);
    enAnim->totalDelta[0]   = MSG_ReadFloat(&msg);
    enAnim->totalDelta[1]   = MSG_ReadFloat(&msg);
    enAnim->totalDelta[2]   = MSG_ReadFloat(&msg);
    enAnim->totalAngleDelta = MSG_ReadFloat(&msg);
    enAnim->numFrames       = MSG_ReadLong(&msg);
    enAnim->nTotalChannels  = MSG_ReadShort(&msg);
    enAnim->bHasDelta       = MSG_ReadByte(&msg) != 0;
    enAnim->bHasUpper       = MSG_ReadByte(&msg) != 0;
    enAnim->bHasMorph       = MSG_ReadByte(&msg) != 0;

    newFrame        = (skelAnimGameFrame_t *)Skel_Alloc(enAnim->numFrames * sizeof(skelAnimGameFrame_t));
    enAnim->m_frame = newFrame;

    for (i = 0; i < enAnim->numFrames; i++) {
        newFrame->bounds[0][0] = MSG_ReadFloat(&msg);
        newFrame->bounds[0][1] = MSG_ReadFloat(&msg);
        newFrame->bounds[0][2] = MSG_ReadFloat(&msg);
        newFrame->bounds[1][0] = MSG_ReadFloat(&msg);
        newFrame->bounds[1][1] = MSG_ReadFloat(&msg);
        newFrame->bounds[1][2] = MSG_ReadFloat(&msg);
        newFrame->radius       = MSG_ReadFloat(&msg);
        newFrame->delta[0]     = MSG_ReadFloat(&msg);
        newFrame->delta[1]     = MSG_ReadFloat(&msg);
        newFrame->delta[2]     = MSG_ReadFloat(&msg);
        newFrame->angleDelta   = MSG_ReadFloat(&msg);
        newFrame->pChannels    = NULL;
        newFrame++;
    }

    enAnim->bounds[0][0] = MSG_ReadFloat(&msg);
    enAnim->bounds[0][1] = MSG_ReadFloat(&msg);
    enAnim->bounds[0][2] = MSG_ReadFloat(&msg);
    enAnim->bounds[1][0] = MSG_ReadFloat(&msg);
    enAnim->bounds[1][1] = MSG_ReadFloat(&msg);
    enAnim->bounds[1][2] = MSG_ReadFloat(&msg);

    enAnim->numFrames      = MSG_ReadLong(&msg);
    enAnim->nTotalChannels = MSG_ReadShort(&msg);

    msgForAnim = msg;

    for (i = 0; i < enAnim->nTotalChannels; i++) {
        int    frameCnt = MSG_ReadShort(&msgForAnim);
        vec4_t channelData;

        for (j = 0; j < frameCnt; j++) {
            MSG_ReadShort(&msgForAnim);
            MSG_ReadShort(&msgForAnim);
            MSG_ReadData(&msgForAnim, channelData, sizeof(vec4_t));
        }
    }

    enAnim->nBytesUsed = MSG_ReadLong(&msgForAnim);

    numChannels = MSG_ReadLong(&msgForAnim);
    enAnim->channelList.ZeroChannels();

    for (i = 0; i < numChannels; i++) {
        const char *name = MSG_ReadString(&msgForAnim);

        if (enAnim->channelList.AddChannel(m_channelNames.RegisterChannel(name)) != i) {
            Com_Printf("^~^~^ Animation '%s' has duplicate channel '%s'\n", path, name);
        }
    }

    ReadEncodedFrames(&msg, enAnim);
    return enAnim;
}

skelAnimDataGameHeader_t *skeletor_c::LoadProcessedAnimEx(const char *path, void *buffer, int len, const char *name)
{
    skelAnimDataGameHeader_t *enAnim;
    int                       i;
    msg_t                     msg;
    int                       numChannels;
    skelAnimGameFrame_t      *newFrame;

    MSG_Init(&msg, (byte *)buffer, len);
    msg.cursize = len;
    MSG_BeginReading(&msg);

    numChannels = MSG_ReadShort(&msg);
    enAnim      = skelAnimDataGameHeader_t::AllocRLEChannelData(numChannels);
    enAnim->channelList.ZeroChannels();
    enAnim->flags           = MSG_ReadLong(&msg);
    enAnim->frameTime       = MSG_ReadFloat(&msg);
    enAnim->totalDelta[0]   = MSG_ReadFloat(&msg);
    enAnim->totalDelta[1]   = MSG_ReadFloat(&msg);
    enAnim->totalDelta[2]   = MSG_ReadFloat(&msg);
    enAnim->totalAngleDelta = MSG_ReadFloat(&msg);
    enAnim->numFrames       = MSG_ReadLong(&msg);
    enAnim->bHasDelta       = MSG_ReadByte(&msg) != 0;
    enAnim->bHasUpper       = MSG_ReadByte(&msg) != 0;
    enAnim->bHasMorph       = MSG_ReadByte(&msg) != 0;

    for (i = 0; i < enAnim->nTotalChannels; i++) {
        enAnim->channelList.AddChannel(m_channelNames.RegisterChannel(MSG_ReadString(&msg)));
    }

    newFrame        = (skelAnimGameFrame_t *)Skel_Alloc(enAnim->numFrames * sizeof(skelAnimGameFrame_t));
    enAnim->m_frame = newFrame;

    for (i = 0; i < enAnim->numFrames; i++) {
        newFrame->bounds[0][0] = MSG_ReadFloat(&msg);
        newFrame->bounds[0][1] = MSG_ReadFloat(&msg);
        newFrame->bounds[0][2] = MSG_ReadFloat(&msg);
        newFrame->bounds[1][0] = MSG_ReadFloat(&msg);
        newFrame->bounds[1][1] = MSG_ReadFloat(&msg);
        newFrame->bounds[1][2] = MSG_ReadFloat(&msg);
        newFrame->radius       = MSG_ReadFloat(&msg);
        newFrame->delta[0]     = MSG_ReadFloat(&msg);
        newFrame->delta[1]     = MSG_ReadFloat(&msg);
        newFrame->delta[2]     = MSG_ReadFloat(&msg);
        newFrame->angleDelta   = MSG_ReadFloat(&msg);
        newFrame->pChannels    = NULL;
        newFrame++;
    }

    enAnim->bounds[0][0] = MSG_ReadFloat(&msg);
    enAnim->bounds[0][1] = MSG_ReadFloat(&msg);
    enAnim->bounds[0][2] = MSG_ReadFloat(&msg);
    enAnim->bounds[1][0] = MSG_ReadFloat(&msg);
    enAnim->bounds[1][1] = MSG_ReadFloat(&msg);
    enAnim->bounds[1][2] = MSG_ReadFloat(&msg);
    ReadEncodedFramesEx(&msg, enAnim);

    return enAnim;
}

namespace {

constexpr char     SKC_CACHE_MAGIC[8]     = {'O', 'M', 'S', 'K', 'C', 'B', '0', '1'};
constexpr uint32_t SKC_CACHE_FORMAT_VER   = 1u;
constexpr uint32_t SKC_CACHE_ENDIAN_TAG   = 0x01020304u;
constexpr size_t   SKC_CACHE_MAX_FILE_LEN = 64u * 1024u * 1024u;
constexpr int32_t  SKC_CACHE_MAX_FRAMES   = 100000;

struct SkcCacheHeader {
    char     magic[8];
    uint32_t formatVersion;
    uint32_t payloadCrc32;
    uint32_t endianTag;
    uint32_t sourceFileLen;
    uint32_t sourceFlags;
    uint32_t reservedPad;
    uint64_t sourceKeyHash;
    uint32_t canonicalPathLen;
    int32_t  animFlags;
    uint32_t nBytesUsed;
    uint8_t  bHasDelta;
    uint8_t  bHasMorph;
    uint8_t  bHasUpper;
    uint8_t  reserved0;
    int32_t  numFrames;
    int32_t  nTotalChannels;
    float    frameTime;
    float    totalDelta[3];
    float    totalAngleDelta;
    float    bounds[2][3];
    uint32_t channelNamesBytes;
    uint32_t channelFramesBytes;
    uint32_t reserved1;
};

struct SkcCacheFrame {
    float bounds[2][3];
    float radius;
    float delta[3];
    float angleDelta;
};

struct SkcCacheChannelDesc {
    uint16_t nFramesInChannel;
    uint8_t  channelType;
    uint8_t  nameLen;
    uint32_t dataOffset;
};

static_assert(sizeof(SkcCacheHeader) == 120, "Unexpected SkcCacheHeader layout");
static_assert(offsetof(SkcCacheHeader, endianTag) == 16, "Unexpected SkcCacheHeader CRC offset");
static_assert(sizeof(SkcCacheFrame) == 44, "Unexpected SkcCacheFrame layout");
static_assert(sizeof(SkcCacheChannelDesc) == 8, "Unexpected SkcCacheChannelDesc layout");

struct Crc32Table {
    uint32_t entries[256];

    Crc32Table()
    {
        for (uint32_t i = 0; i < 256; i++) {
            uint32_t c = i;
            for (int bit = 0; bit < 8; bit++) {
                c = (c & 1u) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
            }
            entries[i] = c;
        }
    }
};

uint64_t SkcFnv1a64(const void *data, size_t len)
{
    uint64_t       hash = 14695981039346656037ULL;
    const uint8_t *p    = (const uint8_t *)data;
    for (size_t i = 0; i < len; i++) {
        hash ^= p[i];
        hash *= 1099511628211ULL;
    }
    return hash;
}

void CanonicalizeSkcPath(const char *path, std::string& out)
{
    out.clear();
    if (!path) {
        return;
    }
    while (*path == '/' || *path == '\\') {
        ++path;
    }
    out.reserve(strlen(path));
    for (const unsigned char *p = (const unsigned char *)path; *p; ++p) {
        unsigned char c = *p;
        if (c == '\\') {
            c = '/';
        } else if (c >= 'A' && c <= 'Z') {
            c = (unsigned char)(c + ('a' - 'A'));
        }
        out.push_back((char)c);
    }
}

size_t SkcFrameSizeForType(channelType_t type)
{
    switch (type) {
    case CHANNEL_ROTATION:
        return sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec4_t);
    case CHANNEL_POSITION:
        return sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(vec3_t);
    case CHANNEL_VALUE:
        return sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(float);
    case CHANNEL_NONE:
    default:
        return 0;
    }
}

bool StripHomeStateBase(const char *homeState, char *baseOut, size_t baseOutSize)
{
    if (!homeState || !homeState[0]) {
        return false;
    }

    Q_strncpyz(baseOut, homeState, baseOutSize);
    size_t len = strlen(baseOut);
    while (len > 1 && (baseOut[len - 1] == '/' || baseOut[len - 1] == '\\')) {
#ifdef _WIN32
        if (len == 3 && baseOut[1] == ':') {
            break;
        }
#endif
        baseOut[--len] = '\0';
    }
    return len > 0;
}

bool BuildSkcCacheFilePath(const char *homeState, uint64_t pathHash, char *outPath, size_t outSize)
{
    char base[MAX_OSPATH];
    if (!StripHomeStateBase(homeState, base, sizeof(base))) {
        return false;
    }

    const int n = Q_snprintf(
        outPath,
        outSize,
        "%s%ccache%cv1%cskc%c%016llx.skcbin",
        base,
        PATH_SEP,
        PATH_SEP,
        PATH_SEP,
        PATH_SEP,
        (unsigned long long)pathHash
    );
    return n > 0 && (size_t)n < outSize;
}

bool EnsureSkcCacheDir(const char *homeState)
{
    static std::string s_lastBase;
    static bool        s_lastOk = false;

    char base[MAX_OSPATH];
    if (!StripHomeStateBase(homeState, base, sizeof(base))) {
        return false;
    }

    if (s_lastBase == base) {
        return s_lastOk;
    }

    char dirCache[MAX_OSPATH];
    char dirV1[MAX_OSPATH];
    char dirSkc[MAX_OSPATH];

    const int n1 = Q_snprintf(dirCache, sizeof(dirCache), "%s%ccache", base, PATH_SEP);
    const int n2 = Q_snprintf(dirV1, sizeof(dirV1), "%s%cv1", dirCache, PATH_SEP);
    const int n3 = Q_snprintf(dirSkc, sizeof(dirSkc), "%s%cskc", dirV1, PATH_SEP);

    bool ok = false;
    if (n1 > 0 && (size_t)n1 < sizeof(dirCache) && n2 > 0 && (size_t)n2 < sizeof(dirV1) && n3 > 0
        && (size_t)n3 < sizeof(dirSkc)) {
        // Attempt directory creation silently without fatal errors if unwritable.
        Sys_Mkdir(base);
        if (Sys_Mkdir(dirCache) && Sys_Mkdir(dirV1) && Sys_Mkdir(dirSkc)) {
            ok = true;
        }
    }

    s_lastBase = base;
    s_lastOk   = ok;
    return ok;
}

uint32_t CurrentProcessId()
{
#ifdef _WIN32
    return (uint32_t)_getpid();
#else
    return (uint32_t)getpid();
#endif
}

} // namespace

uint32_t skeletor_c::ComputeCRC32(const void *data, size_t len)
{
    static const Crc32Table table;
    const uint8_t          *p   = (const uint8_t *)data;
    uint32_t                crc = 0xFFFFFFFFu;
    for (size_t i = 0; i < len; i++) {
        crc = table.entries[(crc ^ p[i]) & 0xFFu] ^ (crc >> 8);
    }
    return crc ^ 0xFFFFFFFFu;
}

bool skeletor_c::SkelDiskCacheEnabled()
{
    static cvar_t *com_assetCache = NULL;
    if (!com_assetCache) {
        com_assetCache = Cvar_Get("com_assetCache", "1", CVAR_ARCHIVE);
    }
    if (!com_assetCache || !com_assetCache->integer) {
        return false;
    }

    cvar_t *r_cache = Cvar_FindVar("r_cache");
    if (r_cache && !r_cache->integer) {
        return false;
    }

    const char *homeState = Cvar_VariableString("fs_homestatepath");
    if (!homeState || !homeState[0]) {
        return false;
    }

    return true;
}

skelAnimDataGameHeader_t *skeletor_c::LoadCachedAnim(
    const char *path, uint32_t sourceFileLen, uint32_t sourceFlags, uint64_t sourceKeyHash
)
{
    if (!path || !path[0] || !SkelDiskCacheEnabled()) {
        return NULL;
    }

    const char *homeState = Cvar_VariableString("fs_homestatepath");
    std::string canonicalPath;
    CanonicalizeSkcPath(path, canonicalPath);
    if (canonicalPath.empty()) {
        return NULL;
    }

    const uint64_t pathHash = SkcFnv1a64(canonicalPath.data(), canonicalPath.size());
    char           filePath[MAX_OSPATH];
    if (!BuildSkcCacheFilePath(homeState, pathHash, filePath, sizeof(filePath))) {
        return NULL;
    }

    FILE *fp = Sys_FOpen(filePath, "rb");
    if (!fp) {
        return NULL;
    }

    if (fseek(fp, 0, SEEK_END) != 0) {
        fclose(fp);
        return NULL;
    }
    const long fileLen = ftell(fp);
    if (fileLen < (long)sizeof(SkcCacheHeader) || (size_t)fileLen > SKC_CACHE_MAX_FILE_LEN
        || fseek(fp, 0, SEEK_SET) != 0) {
        fclose(fp);
        return NULL;
    }

    std::vector<uint8_t> raw((size_t)fileLen);
    if (fread(raw.data(), 1, raw.size(), fp) != raw.size()) {
        fclose(fp);
        return NULL;
    }
    fclose(fp);

    SkcCacheHeader hdr;
    memcpy(&hdr, raw.data(), sizeof(hdr));

    if (memcmp(hdr.magic, SKC_CACHE_MAGIC, sizeof(SKC_CACHE_MAGIC)) != 0
        || hdr.formatVersion != SKC_CACHE_FORMAT_VER || hdr.endianTag != SKC_CACHE_ENDIAN_TAG
        || hdr.sourceFileLen != sourceFileLen || hdr.sourceFlags != sourceFlags
        || hdr.sourceKeyHash != sourceKeyHash || hdr.canonicalPathLen != canonicalPath.size()
        || hdr.numFrames < 0 || hdr.numFrames > SKC_CACHE_MAX_FRAMES || hdr.nTotalChannels < 0
        || hdr.nTotalChannels > MAX_GLOBAL_FROM_LOCAL || hdr.bHasDelta > 1 || hdr.bHasMorph > 1
        || hdr.bHasUpper > 1) {
        return NULL;
    }

    const uint64_t framesBytes  = (uint64_t)hdr.numFrames * sizeof(SkcCacheFrame);
    const uint64_t descsBytes   = (uint64_t)hdr.nTotalChannels * sizeof(SkcCacheChannelDesc);
    const uint64_t expectedSize = (uint64_t)sizeof(SkcCacheHeader) + (uint64_t)hdr.canonicalPathLen
                                + framesBytes + descsBytes + (uint64_t)hdr.channelNamesBytes
                                + (uint64_t)hdr.channelFramesBytes;
    if (expectedSize != (uint64_t)raw.size()) {
        return NULL;
    }

    const size_t   crcStart = offsetof(SkcCacheHeader, endianTag);
    const uint32_t crc      = ComputeCRC32(raw.data() + crcStart, raw.size() - crcStart);
    if (crc != hdr.payloadCrc32) {
        return NULL;
    }

    const uint8_t *cursor = raw.data() + sizeof(SkcCacheHeader);
    if (memcmp(cursor, canonicalPath.data(), canonicalPath.size()) != 0) {
        return NULL;
    }
    cursor += hdr.canonicalPathLen;

    const uint8_t *framesPtr = cursor;
    cursor += (size_t)framesBytes;

    const uint8_t *descsPtr = cursor;
    cursor += (size_t)descsBytes;

    const uint8_t *namesPtr = cursor;
    cursor += hdr.channelNamesBytes;

    const uint8_t *chanFramesPtr = cursor;

    // Validate every channel descriptor and name before allocating any engine memory.
    uint32_t nameOffset = 0;
    for (int32_t i = 0; i < hdr.nTotalChannels; i++) {
        SkcCacheChannelDesc desc;
        memcpy(&desc, descsPtr + (size_t)i * sizeof(desc), sizeof(desc));

        if (desc.channelType > CHANNEL_VALUE || desc.nameLen >= MAX_CHANNEL_NAME
            || (uint64_t)nameOffset + desc.nameLen > hdr.channelNamesBytes) {
            return NULL;
        }

        if (desc.nameLen == 0) {
            if (desc.channelType != CHANNEL_NONE || desc.nFramesInChannel != 0) {
                return NULL;
            }
        } else {
            char chanName[MAX_CHANNEL_NAME];
            memcpy(chanName, namesPtr + nameOffset, desc.nameLen);
            chanName[desc.nameLen] = '\0';
            if (memchr(chanName, '\0', desc.nameLen) != NULL) {
                return NULL;
            }
            if (GetBoneChannelType(chanName) != (channelType_t)desc.channelType) {
                return NULL;
            }
        }
        nameOffset += desc.nameLen;

        if (desc.channelType == CHANNEL_NONE) {
            if (desc.nFramesInChannel != 0) {
                return NULL;
            }
        } else if (desc.nFramesInChannel > 0) {
            if (desc.nFramesInChannel > 32767u || (desc.dataOffset & 7u) != 0) {
                return NULL;
            }
            const size_t   frameSize = SkcFrameSizeForType((channelType_t)desc.channelType);
            const uint64_t chanBytes = (uint64_t)desc.nFramesInChannel * frameSize;
            if ((uint64_t)desc.dataOffset + chanBytes > hdr.channelFramesBytes) {
                return NULL;
            }
        }
    }
    if (nameOffset != hdr.channelNamesBytes) {
        return NULL;
    }

    // Allocate the entire animation header, frame metadata array, and all channel frame arrays in one slab.
    const size_t chanHdrExtra   = hdr.nTotalChannels > 1 ? (size_t)(hdr.nTotalChannels - 1) : 0;
    const size_t headerBytes    = sizeof(skelAnimDataGameHeader_t) + chanHdrExtra * sizeof(skanChannelHdr);
    const size_t framesOffset   = PAD(headerBytes, alignof(skelAnimGameFrame_t));
    const size_t framesSlabSize = (size_t)hdr.numFrames * sizeof(skelAnimGameFrame_t);
    const size_t chanDataOffset = PAD(framesOffset + framesSlabSize, alignof(void *));
    const size_t totalSlabBytes = chanDataOffset + (size_t)hdr.channelFramesBytes;

    if (totalSlabBytes > (size_t)INT_MAX) {
        return NULL;
    }

    byte *slab = (byte *)Skel_Alloc(totalSlabBytes);
    if (!slab) {
        return NULL;
    }
    memset(slab, 0, framesOffset);

    skelAnimDataGameHeader_t *enAnim = (skelAnimDataGameHeader_t *)slab;
    enAnim->flags                    = hdr.animFlags;
    enAnim->nBytesUsed               = hdr.nBytesUsed;
    enAnim->bHasDelta                = hdr.bHasDelta != 0;
    enAnim->bHasMorph                = hdr.bHasMorph != 0;
    enAnim->bHasUpper                = hdr.bHasUpper != 0;
    enAnim->bContiguousSlab          = true;
    enAnim->numFrames                = hdr.numFrames;
    enAnim->totalDelta.x             = hdr.totalDelta[0];
    enAnim->totalDelta.y             = hdr.totalDelta[1];
    enAnim->totalDelta.z             = hdr.totalDelta[2];
    enAnim->totalAngleDelta          = hdr.totalAngleDelta;
    enAnim->frameTime                = hdr.frameTime;
    enAnim->bounds[0].x              = hdr.bounds[0][0];
    enAnim->bounds[0].y              = hdr.bounds[0][1];
    enAnim->bounds[0].z              = hdr.bounds[0][2];
    enAnim->bounds[1].x              = hdr.bounds[1][0];
    enAnim->bounds[1].y              = hdr.bounds[1][1];
    enAnim->bounds[1].z              = hdr.bounds[1][2];
    enAnim->nTotalChannels           = (short int)hdr.nTotalChannels;

    if (hdr.numFrames > 0) {
        skelAnimGameFrame_t *dstFrames = (skelAnimGameFrame_t *)(slab + framesOffset);
        enAnim->m_frame                = dstFrames;
        for (int32_t i = 0; i < hdr.numFrames; i++) {
            SkcCacheFrame src;
            memcpy(&src, framesPtr + (size_t)i * sizeof(src), sizeof(src));
            dstFrames[i].bounds[0].x = src.bounds[0][0];
            dstFrames[i].bounds[0].y = src.bounds[0][1];
            dstFrames[i].bounds[0].z = src.bounds[0][2];
            dstFrames[i].bounds[1].x = src.bounds[1][0];
            dstFrames[i].bounds[1].y = src.bounds[1][1];
            dstFrames[i].bounds[1].z = src.bounds[1][2];
            dstFrames[i].radius      = src.radius;
            dstFrames[i].delta.x     = src.delta[0];
            dstFrames[i].delta.y     = src.delta[1];
            dstFrames[i].delta.z     = src.delta[2];
            dstFrames[i].angleDelta  = src.angleDelta;
            dstFrames[i].pChannels   = NULL;
        }
    } else {
        enAnim->m_frame = NULL;
    }

    if (hdr.channelFramesBytes > 0) {
        memcpy(slab + chanDataOffset, chanFramesPtr, hdr.channelFramesBytes);
    }

    enAnim->channelList.InitChannels();
    enAnim->channelList.ZeroChannels();

    nameOffset = 0;
    for (int32_t i = 0; i < hdr.nTotalChannels; i++) {
        SkcCacheChannelDesc desc;
        memcpy(&desc, descsPtr + (size_t)i * sizeof(desc), sizeof(desc));

        int localIdx;
        if (desc.nameLen == 0) {
            localIdx = enAnim->channelList.AddChannel(-1);
        } else {
            char chanName[MAX_CHANNEL_NAME];
            memcpy(chanName, namesPtr + nameOffset, desc.nameLen);
            chanName[desc.nameLen] = '\0';
            localIdx               = enAnim->channelList.AddChannel(m_channelNames.RegisterChannel(chanName));
        }
        if (localIdx != i) {
            skelAnimDataGameHeader_t::DeallocAnimData(enAnim);
            return NULL;
        }
        nameOffset += desc.nameLen;

        if (desc.channelType != CHANNEL_NONE && desc.nFramesInChannel > 0) {
            enAnim->ary_channels[i].nFramesInChannel = (short int)desc.nFramesInChannel;
            enAnim->ary_channels[i].ary_frames = (skanGameFrame *)(slab + chanDataOffset + desc.dataOffset);
        } else {
            enAnim->ary_channels[i].nFramesInChannel = 0;
            enAnim->ary_channels[i].ary_frames       = NULL;
        }
    }

    enAnim->channelList.PackChannels();
    return enAnim;
}

void skeletor_c::SaveCachedAnim(
    const skelAnimDataGameHeader_t *enAnim,
    const char                     *path,
    uint32_t                        sourceFileLen,
    uint32_t                        sourceFlags,
    uint64_t                        sourceKeyHash
)
{
    if (!enAnim || !path || !path[0] || !SkelDiskCacheEnabled()) {
        return;
    }

    if (enAnim->numFrames < 0 || enAnim->numFrames > SKC_CACHE_MAX_FRAMES || enAnim->nTotalChannels < 0
        || enAnim->nTotalChannels > MAX_GLOBAL_FROM_LOCAL
        || enAnim->channelList.NumChannels() != enAnim->nTotalChannels) {
        return;
    }

    if (enAnim->numFrames > 0 && !enAnim->m_frame) {
        return;
    }

    const char *homeState = Cvar_VariableString("fs_homestatepath");
    std::string canonicalPath;
    CanonicalizeSkcPath(path, canonicalPath);
    if (canonicalPath.empty() || canonicalPath.size() > 4096) {
        return;
    }

    std::vector<SkcCacheChannelDesc> descs((size_t)enAnim->nTotalChannels);
    std::vector<uint8_t>             namesBlob;
    uint64_t                         chanDataCursor = 0;

    for (int i = 0; i < enAnim->nTotalChannels; i++) {
        const char           *chanName = enAnim->channelList.ChannelName(&m_channelNames, i);
        const skanChannelHdr *pChannel = &enAnim->ary_channels[i];
        SkcCacheChannelDesc&  desc     = descs[(size_t)i];
        memset(&desc, 0, sizeof(desc));

        if (!chanName || !chanName[0]) {
            desc.channelType      = (uint8_t)CHANNEL_NONE;
            desc.nameLen          = 0;
            desc.nFramesInChannel = 0;
            desc.dataOffset       = 0;
            continue;
        }

        const size_t nameLen = strlen(chanName);
        if (nameLen >= MAX_CHANNEL_NAME) {
            return;
        }

        const channelType_t type = GetBoneChannelType(chanName);
        desc.channelType         = (uint8_t)type;
        desc.nameLen             = (uint8_t)nameLen;
        namesBlob.insert(namesBlob.end(), (const uint8_t *)chanName, (const uint8_t *)chanName + nameLen);

        if (type == CHANNEL_NONE || pChannel->nFramesInChannel <= 0 || !pChannel->ary_frames) {
            desc.nFramesInChannel = 0;
            desc.dataOffset       = 0;
        } else {
            const size_t frameSize = SkcFrameSizeForType(type);
            chanDataCursor         = PAD(chanDataCursor, (uint64_t)8);
            if (chanDataCursor > UINT32_MAX) {
                return;
            }
            desc.nFramesInChannel = (uint16_t)pChannel->nFramesInChannel;
            desc.dataOffset       = (uint32_t)chanDataCursor;
            chanDataCursor += (uint64_t)pChannel->nFramesInChannel * frameSize;
            if (chanDataCursor > SKC_CACHE_MAX_FILE_LEN) {
                return;
            }
        }
    }

    const uint64_t framesBytes = (uint64_t)enAnim->numFrames * sizeof(SkcCacheFrame);
    const uint64_t descsBytes  = (uint64_t)enAnim->nTotalChannels * sizeof(SkcCacheChannelDesc);
    const uint64_t totalSize   = (uint64_t)sizeof(SkcCacheHeader) + (uint64_t)canonicalPath.size()
                               + framesBytes + descsBytes + (uint64_t)namesBlob.size() + chanDataCursor;
    if (totalSize > SKC_CACHE_MAX_FILE_LEN) {
        return;
    }

    if (!EnsureSkcCacheDir(homeState)) {
        return;
    }

    std::vector<uint8_t> out((size_t)totalSize, 0);

    SkcCacheHeader hdr;
    memset(&hdr, 0, sizeof(hdr));
    memcpy(hdr.magic, SKC_CACHE_MAGIC, sizeof(SKC_CACHE_MAGIC));
    hdr.formatVersion      = SKC_CACHE_FORMAT_VER;
    hdr.endianTag          = SKC_CACHE_ENDIAN_TAG;
    hdr.sourceFileLen      = sourceFileLen;
    hdr.sourceFlags        = sourceFlags;
    hdr.sourceKeyHash      = sourceKeyHash;
    hdr.canonicalPathLen   = (uint32_t)canonicalPath.size();
    hdr.animFlags          = enAnim->flags;
    hdr.nBytesUsed         = (uint32_t)enAnim->nBytesUsed;
    hdr.bHasDelta          = enAnim->bHasDelta ? 1u : 0u;
    hdr.bHasMorph          = enAnim->bHasMorph ? 1u : 0u;
    hdr.bHasUpper          = enAnim->bHasUpper ? 1u : 0u;
    hdr.numFrames          = enAnim->numFrames;
    hdr.nTotalChannels     = enAnim->nTotalChannels;
    hdr.frameTime          = enAnim->frameTime;
    hdr.totalDelta[0]      = enAnim->totalDelta.x;
    hdr.totalDelta[1]      = enAnim->totalDelta.y;
    hdr.totalDelta[2]      = enAnim->totalDelta.z;
    hdr.totalAngleDelta    = enAnim->totalAngleDelta;
    hdr.bounds[0][0]       = enAnim->bounds[0].x;
    hdr.bounds[0][1]       = enAnim->bounds[0].y;
    hdr.bounds[0][2]       = enAnim->bounds[0].z;
    hdr.bounds[1][0]       = enAnim->bounds[1].x;
    hdr.bounds[1][1]       = enAnim->bounds[1].y;
    hdr.bounds[1][2]       = enAnim->bounds[1].z;
    hdr.channelNamesBytes  = (uint32_t)namesBlob.size();
    hdr.channelFramesBytes = (uint32_t)chanDataCursor;

    uint8_t *dst = out.data() + sizeof(SkcCacheHeader);
    memcpy(dst, canonicalPath.data(), canonicalPath.size());
    dst += canonicalPath.size();

    for (int i = 0; i < enAnim->numFrames; i++) {
        const skelAnimGameFrame_t& src = enAnim->m_frame[i];
        SkcCacheFrame              rec;
        rec.bounds[0][0] = src.bounds[0].x;
        rec.bounds[0][1] = src.bounds[0].y;
        rec.bounds[0][2] = src.bounds[0].z;
        rec.bounds[1][0] = src.bounds[1].x;
        rec.bounds[1][1] = src.bounds[1].y;
        rec.bounds[1][2] = src.bounds[1].z;
        rec.radius       = src.radius;
        rec.delta[0]     = src.delta.x;
        rec.delta[1]     = src.delta.y;
        rec.delta[2]     = src.delta.z;
        rec.angleDelta   = src.angleDelta;
        memcpy(dst, &rec, sizeof(rec));
        dst += sizeof(rec);
    }

    if (!descs.empty()) {
        memcpy(dst, descs.data(), (size_t)descsBytes);
        dst += (size_t)descsBytes;
    }

    if (!namesBlob.empty()) {
        memcpy(dst, namesBlob.data(), namesBlob.size());
        dst += namesBlob.size();
    }

    uint8_t *chanFramesBase = dst;
    for (int i = 0; i < enAnim->nTotalChannels; i++) {
        const SkcCacheChannelDesc& desc = descs[(size_t)i];
        if (desc.channelType != CHANNEL_NONE && desc.nFramesInChannel > 0) {
            const size_t frameSize = SkcFrameSizeForType((channelType_t)desc.channelType);
            const size_t byteLen   = (size_t)desc.nFramesInChannel * frameSize;
            memcpy(chanFramesBase + desc.dataOffset, enAnim->ary_channels[i].ary_frames, byteLen);
        }
    }

    memcpy(out.data(), &hdr, sizeof(hdr));
    const size_t crcStart = offsetof(SkcCacheHeader, endianTag);
    hdr.payloadCrc32      = ComputeCRC32(out.data() + crcStart, out.size() - crcStart);
    memcpy(out.data(), &hdr, sizeof(hdr));

    const uint64_t pathHash = SkcFnv1a64(canonicalPath.data(), canonicalPath.size());
    char           finalPath[MAX_OSPATH];
    if (!BuildSkcCacheFilePath(homeState, pathHash, finalPath, sizeof(finalPath))) {
        return;
    }

    static std::atomic<uint32_t> s_tmpCounter {0};
    const uint32_t               seq = s_tmpCounter.fetch_add(1u, std::memory_order_relaxed);
    char                         tmpPath[MAX_OSPATH];
    const int                    tmpLen = Q_snprintf(
        tmpPath, sizeof(tmpPath), "%s.tmp.%u.%u", finalPath, (unsigned)CurrentProcessId(), (unsigned)seq
    );
    if (tmpLen <= 0 || (size_t)tmpLen >= sizeof(tmpPath)) {
        return;
    }

    FILE *fp = Sys_FOpen(tmpPath, "wb");
    if (!fp) {
        return;
    }

    const size_t written = fwrite(out.data(), 1, out.size(), fp);
    const int    closed  = fclose(fp);
    if (written != out.size() || closed != 0) {
        remove(tmpPath);
        return;
    }

    if (rename(tmpPath, finalPath) != 0) {
#ifdef _WIN32
        remove(finalPath);
        if (rename(tmpPath, finalPath) != 0) {
            remove(tmpPath);
        }
#else
        remove(tmpPath);
#endif
    }
}
