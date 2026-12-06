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

// skeletor.cpp : Skeletor

#include "q_shared.h"
#include "qcommon.h"
#include "skeletor.h"
#include "../corepp/tiki.h"

static_assert(
    offsetof(skanGameFrame, nFrameNum) == 0 && offsetof(skanGameFrame, nPrevFrameIndex) == 2
        && offsetof(skanGameFrame, pChannelData) == 4 && sizeof(skanGameFrame) == 8,
    "Unexpected skanGameFrame layout"
);

#define EPSILON 0.000000000001f

ChannelNameTable *skeletor_c::ChannelNames()
{
    return &m_channelNames;
}

int skelAnimDataGameHeader_s::GetFrameNums(
    float timeSeconds, float timeTolerance, int *beforeFrame, int *afterFrame, float *beforeWeight, float *afterWeight
)
{
    int frameNum1;
    int frameNum2;

    frameNum1 = (int)(timeSeconds / frameTime);
    if (frameNum1 < 0) {
        // Fixed in OPM
        //  Prevent negative frame numbers
        frameNum1 = 0;
    }
    frameNum2 = frameNum1 + 1;

    *afterWeight = (timeSeconds / frameTime) - (float)frameNum1;

    if ((1.0 - *afterWeight) * frameTime < timeTolerance || *afterWeight * frameTime < timeTolerance) {
        if (*afterWeight > 0.5) {
            frameNum1++;
        }

        if (frameNum1 >= numFrames) {
            if ((flags & TAF_DELTADRIVEN)) {
                frameNum1 %= numFrames;
            } else {
                frameNum1 = numFrames - 1;
            }
        }

        *beforeFrame  = frameNum1;
        *beforeWeight = 1.0;
        *afterFrame   = 0;
        *afterWeight  = 0.0;

        return 1;
    } else if (frameNum2 >= numFrames) {
        if ((flags & TAF_DELTADRIVEN)) {
            frameNum2 %= numFrames;
        } else {
            frameNum2 = numFrames - 1;
        }

        if (frameNum1 >= numFrames) {
            if ((flags & TAF_DELTADRIVEN)) {
                frameNum1 %= numFrames;
            } else {
                *beforeFrame  = numFrames - 1;
                *beforeWeight = 1.0;
                return 1;
            }
        }
    }

    *beforeFrame  = frameNum1;
    *afterFrame   = frameNum2;
    *beforeWeight = 1.0 - *afterWeight;

    return 2;
}

SkelVec3 skelAnimDataGameHeader_s::GetDeltaOverTime(float time1, float time2)
{
    float    deltaWeight1;
    int      frameNum1;
    float    deltaWeight2;
    int      frameNum2;
    SkelVec3 delta;
    int      currFrame;
    float    s, d;

    if (!m_frame || numFrames <= 0 || frameTime <= 0 || time1 < 0 || time2 <= time1) {
        delta.set(0, 0, 0);
        return delta;
    }

    deltaWeight1 = time1 / frameTime;
    deltaWeight2 = time2 / frameTime;
    frameNum1    = ceil(deltaWeight1);
    frameNum2    = ceil(deltaWeight2);

    d = frameNum1 - deltaWeight1;
    s = 1.0 - (frameNum2 - deltaWeight2);

    if (frameNum1 < frameNum2) {
        delta = m_frame[frameNum1 % numFrames].delta;
        VectorScale(delta, d, delta);

        for (currFrame = frameNum1 + 1; currFrame < frameNum2; currFrame++) {
            delta += m_frame[currFrame % numFrames].delta;
        }

        delta.x += m_frame[frameNum2 % numFrames].delta.x * s;
        delta.y += m_frame[frameNum2 % numFrames].delta.y * s;
        delta.z += m_frame[frameNum2 % numFrames].delta.z * s;
    } else {
        s       = s - (1.0 - d);
        delta.x = m_frame[frameNum2 % numFrames].delta.x * s;
        delta.y = m_frame[frameNum2 % numFrames].delta.y * s;
        delta.z = m_frame[frameNum2 % numFrames].delta.z * s;
    }

    if (delta.x > -0.001f && delta.x < 0.001f) {
        delta.x = 0;
    }
    if (delta.y > -0.001f && delta.y < 0.001f) {
        delta.y = 0;
    }
    if (delta.z > -0.001f && delta.z < 0.001f) {
        delta.z = 0;
    }

    return delta;
}

float skelAnimDataGameHeader_s::GetAngularDeltaOverTime(float time1, float time2)
{
    float deltaWeight1;
    int   frameNum1;
    float deltaWeight2;
    int   frameNum2;
    float delta;
    int   currFrame;
    float s, d;

    if (!m_frame || numFrames <= 0 || frameTime <= 0 || time1 < 0 || time2 <= time1) {
        return 0.0f;
    }

    deltaWeight1 = time1 / frameTime;
    deltaWeight2 = time2 / frameTime;
    frameNum1    = ceil(deltaWeight1);
    frameNum2    = ceil(deltaWeight2);

    d     = frameNum1 - deltaWeight1;
    s     = 1.0 - (frameNum2 - deltaWeight2);
    delta = 0;

    if (frameNum1 < frameNum2) {
        delta = m_frame[frameNum1 % numFrames].angleDelta * d;

        for (currFrame = frameNum1 + 1; currFrame < frameNum2; currFrame++) {
            delta += m_frame[currFrame % numFrames].angleDelta;
        }

        delta += m_frame[frameNum2 % numFrames].angleDelta * s;
    } else {
        s     = s - (1.0 - d);
        delta = m_frame[frameNum2 % numFrames].angleDelta * s;
    }

    if (delta > -0.001f && delta < 0.001f) {
        delta = 0;
    }

    return delta;
}

skelAnimDataGameHeader_t *skelAnimDataGameHeader_s::AllocAnimData(size_t numFrames, size_t numChannels)
{
    skelAnimDataGameHeader_t *data;

    const size_t animSize =
        sizeof(skelAnimDataGameHeader_t) + (16 * (3 * numFrames - 3)) + 16 * numChannels * numFrames;

    data                  = (skelAnimDataGameHeader_t *)Skel_Alloc(animSize);
    data->flags           = 0;
    data->bContiguousSlab = false;
    data->m_frame         = NULL;
    data->channelList.InitChannels();
    data->nBytesUsed = animSize;
    data->numFrames  = numFrames;
    return data;
}

skelAnimDataGameHeader_s *skelAnimDataGameHeader_s::AllocRLEChannelData(size_t numChannels)
{
    size_t                    animSize;
    skelAnimDataGameHeader_t *data;

    animSize = sizeof(skelAnimDataGameHeader_t) + (numChannels > 1 ? numChannels - 1 : 0) * sizeof(skanChannelHdr);
    data     = (skelAnimDataGameHeader_t *)Skel_Alloc(animSize);
    memset((void *)data, 0, animSize);
    data->flags           = 0;
    data->bContiguousSlab = false;
    data->nTotalChannels  = (short int)numChannels;
    data->channelList.InitChannels();
    data->nBytesUsed = animSize;
    return data;
}

skeletor_c::skeletor_c(dtiki_t *tiki)
{
    int               numBones;
    int               mesh;
    skelHeaderGame_t *skelmodel;

    m_Tiki = tiki;

    m_frameBounds[0].set(-32, -32, 0);
    m_frameBounds[1].set(32, 32, 28);
    m_frameRadius                 = 64;
    m_frameList.numActionFrames   = 0;
    m_frameList.numMovementFrames = 0;
    m_targetLookLeft              = -1;
    m_targetLookRight             = -1;
    m_targetLookUp                = -1;
    m_targetLookDown              = -1;
    m_targetLookCrossed           = -1;
    m_targetBlink                 = -1;

    VectorClear(m_eyeTargetPos);
    VectorClear(m_eyePrevTargetPos);

    m_timeNextBlink = Sys_Milliseconds();
    numBones        = m_Tiki->m_boneList.NumChannels();
    m_bone          = (skelBone_Base **)Skel_Alloc(numBones * sizeof(skelBone_Base *));
    memset(m_bone, 0, numBones * sizeof(skelBone_Base *));

    for (mesh = 0; mesh < m_Tiki->numMeshes; mesh++) {
        skelmodel = TIKI_GetSkel(m_Tiki->mesh[mesh]);
        SkeletorLoadBonesFromBuffer(&m_Tiki->m_boneList, skelmodel, m_bone);
        LoadMorphTargetNames(skelmodel);
    }

    m_headBoneIndex = m_Tiki->GetBoneNumFromName("Bip01 Head");
}

skeletor_c::~skeletor_c()
{
    int i;

    for (i = 0; i < m_Tiki->m_boneList.m_numChannels; i++) {
        delete m_bone[i];
    }

    Skel_Free(m_bone);
    m_bone = NULL;
}

void skelAnimDataGameHeader_s::DeallocAnimData(skelAnimDataGameHeader_t *data)
{
    skanChannelHdr *pChannel;
    int             i;
    int             channelType;

    if (!data) {
        return;
    }

    if (!data->bContiguousSlab) {
        for (i = 0; i < data->nTotalChannels; i++) {
            pChannel    = &data->ary_channels[i];
            channelType = GetBoneChannelType(data->channelList.ChannelName(skeletor_c::ChannelNames(), i));

            if (channelType != CHANNEL_NONE && pChannel->ary_frames) {
                Skel_Free(pChannel->ary_frames);
            }
        }
    }

    data->channelList.CleanUpChannels();

    if (!data->bContiguousSlab && data->m_frame) {
        Skel_Free(data->m_frame);
    }

    Skel_Free(data);
}

void ConvertToRotationName(const char *boneName, char *rotChannelName)
{
    strcpy(rotChannelName, boneName);
    strcat(rotChannelName, " rot");
}

void ConvertToPositionName(const char *boneName, char *posChannelName)
{
    strcpy(posChannelName, boneName);
    strcat(posChannelName, " rot");
}

void ConvertToFKRotationName(const char *boneName, char *rotChannelName)
{
    strcpy(rotChannelName, boneName);
    strcat(rotChannelName, " rot");
    strcat(rotChannelName, "FK");
}

void ConvertToFKPositionName(const char *boneName, char *rotChannelName)
{
    strcpy(rotChannelName, boneName);
    strcat(rotChannelName, " pos");
    strcat(rotChannelName, "FK");
}

int GetHighestFloat(float *selection)
{
    float currentHighest;
    int   currentHighestIndex;
    int   i;

    currentHighest      = selection[0];
    currentHighestIndex = 0;

    for (i = 0; i < 8; i++) {
        if (selection[i] > currentHighest) {
            currentHighest      = selection[i];
            currentHighestIndex = i;
        }
    }

    return currentHighestIndex;
}

void AddToBounds(SkelVec3 *bounds, SkelVec3 *newBounds)
{
    int i;

    for (i = 0; i < 3; i++) {
        if (bounds[0][i] > newBounds[0][i]) {
            bounds[0][i] = newBounds[0][i];
        }

        if (bounds[1][i] < newBounds[1][i]) {
            bounds[1][i] = newBounds[1][i];
        }
    }
}

void skeletor_c::SetPose(
    const frameInfo_t *frameInfo, const int *contIndices, const vec4_t *contValues, float actionWeight
)
{
    skelAnimDataGameHeader_t *animData;
    short int                *aliases;
    int                       boneNum;
    int                       blendNum;
    int                       i;
    int                       blendFrame;
    int                       movementBlendFrame;
    int                       actionBlendFrame;
    int                       realAnimIndex;
    int                       beforeFrame;
    int                       afterFrame;
    float                     beforeWeight;
    float                     afterWeight;
    int                       numFramesAdded;
    float                     cutoff_weight;
    int                       contNum;
    float                     animWeight;
    skanBlendInfo            *frame1, *frame2;

    for (i = 0; i < m_Tiki->m_boneList.NumChannels(); i++) {
        m_bone[i]->m_controller = NULL;
        m_bone[i]->m_isDirty    = true;
    }

    if (contIndices && contValues) {
        for (contNum = 0; contNum < 5; contNum++) {
            boneNum = contIndices[contNum];
            // Added in 2.0.
            //  Make sure the bone is a valid channel
            if (boneNum < 0 || boneNum >= m_Tiki->m_boneList.NumChannels()) {
                continue;
            }

            cutoff_weight = (contValues[contNum][3] - 1.0) * (contValues[contNum][3] - 1.0);
            if (cutoff_weight >= EPSILON) {
                m_bone[boneNum]->m_controller = (float *)contValues[contNum];
            }
        }
    }

    for (i = 0; i < 3; i++) {
        m_frameBounds[0][i] = -2.0f;
        m_frameBounds[1][i] = 2.0f;
    }

    m_frameRadius      = 2.0f;
    animWeight         = 0.0f;
    movementBlendFrame = 0;
    actionBlendFrame   = MAX_SKEL_BLEND_MOVEMENT_FRAMES;
    aliases            = m_Tiki->a->m_aliases;

    for (blendNum = 0; blendNum < MAX_FRAMEINFOS; blendNum++) {
        const frameInfo_t& currentFrame = frameInfo[blendNum];

        if (currentFrame.index >= 0 && currentFrame.index < m_Tiki->a->num_anims && animWeight < currentFrame.weight) {
            animWeight = currentFrame.weight;
        }
    }

    cutoff_weight = animWeight * 0.01f;

    for (blendNum = 0; blendNum < MAX_FRAMEINFOS; blendNum++) {
        const frameInfo_t& currentFrame = frameInfo[blendNum];

        if (currentFrame.weight <= cutoff_weight) {
            continue;
        }

        // Added in 2.0.
        //  Validate the index number
        if (currentFrame.index < 0 || currentFrame.index >= m_Tiki->a->num_anims) {
            continue;
        }

        realAnimIndex = aliases[currentFrame.index];
        // Added in 2.0.
        //  Check if the alias is within bounds
        if (realAnimIndex < 0 || realAnimIndex >= MAX_TIKI_ALIASES) {
            continue;
        }

        animData = SkeletorCacheGetData(realAnimIndex);
        // Added in 2.0.
        //  Make sure the anim data is valid
        if (!animData) {
            continue;
        }

        if (animData->bHasDelta) {
            blendFrame = movementBlendFrame;
        } else {
            blendFrame = actionBlendFrame;
        }

        beforeWeight = 0.0;
        afterWeight  = 0.0;
        beforeFrame  = 0.0;
        afterFrame   = 0.0;

        numFramesAdded =
            animData->GetFrameNums(currentFrame.time, 0.001f, &beforeFrame, &afterFrame, &beforeWeight, &afterWeight);

        frame1                 = &m_frameList.m_blendInfo[blendFrame];
        frame1->frame          = beforeFrame;
        frame1->pAnimationData = animData;
        frame1->weight         = beforeWeight * currentFrame.weight;

        AddToBounds(m_frameBounds, animData->bounds);

        if (frame1->pAnimationData->m_frame[frame1->frame].radius > m_frameRadius) {
            m_frameRadius = frame1->pAnimationData->m_frame[frame1->frame].radius;
        }

        if (numFramesAdded == 2) {
            frame2                 = &m_frameList.m_blendInfo[blendFrame + 1];
            frame2->frame          = afterFrame;
            frame2->pAnimationData = animData;
            frame2->weight         = afterWeight * currentFrame.weight;
            AddToBounds(m_frameBounds, animData->bounds);

            if (frame2->pAnimationData->m_frame[frame2->frame].radius > m_frameRadius) {
                m_frameRadius = frame2->pAnimationData->m_frame[frame2->frame].radius;
            }
        }

        if (animData->bHasDelta) {
            movementBlendFrame = blendFrame + numFramesAdded;
        } else {
            actionBlendFrame = blendFrame + numFramesAdded;
        }
    }

    for (i = 0; i < 3; i++) {
        m_frameBounds[0][i] += -7.0f;
        m_frameBounds[1][i] += 7.0f;
    }

    m_frameList.numMovementFrames = movementBlendFrame;
    m_frameList.numActionFrames   = actionBlendFrame - MAX_SKEL_BLEND_MOVEMENT_FRAMES;
    m_frameList.actionWeight      = actionWeight;

    assert(m_frameList.numMovementFrames < MAX_SKEL_BLEND_MOVEMENT_FRAMES);
    assert(m_frameList.numActionFrames < MAX_SKEL_BLEND_ACTION_FRAMES);
}

static SkelMat4 GetGlobalDefaultPosition(skelBone_Base *bone)
{
    SkelMat4 lLocalPosition;
    SkelMat4 lGlobalPosition;
    SkelMat4 lParentGlobalPosition;

    lLocalPosition = bone->GetTransform(NULL);

    if (bone->Parent()) {
        //lParentGlobalPosition = GetGlobalDefaultPosition( bone->Parent() );
        //lGlobalPosition.Multiply( lParentGlobalPosition, lLocalPosition );
        lGlobalPosition = lLocalPosition;
    } else {
        lGlobalPosition = lLocalPosition;
    }

    return lGlobalPosition;
}

SkelMat4 GlobalToLocal(skelBone_Base *bone, SkelMat4 pGlobalPosition)
{
    SkelMat4 lLocalPosition;
    SkelMat4 lParentGlobalPosition;

    if (bone->Parent()) {
        lParentGlobalPosition = GetGlobalDefaultPosition(bone->Parent());
        lParentGlobalPosition.Inverse();
        lLocalPosition.Multiply(lParentGlobalPosition, pGlobalPosition);
    } else {
        lLocalPosition = pGlobalPosition;
    }

    return lLocalPosition;
}

void BoneGetFrames(
    skelHeaderGame_t         *skelmodel,
    skelAnimDataGameHeader_t *animData,
    skelChannelList_c        *boneList,
    int                       boneNum,
    Container<skanAnimFrame>& outFrames
)
{
    int             numBones;
    skelBone_Base **bone;
    int             i;
    skanAnimFrame   frame;
    int             localChannelNum;

    outFrames.FreeObjectList();

    numBones = boneList->NumChannels();

    bone = (skelBone_Base **)Skel_Alloc(sizeof(skelBone_Base *) * numBones);
    memset(bone, 0, sizeof(skelBone_Base *) * numBones);

    SkeletorLoadBonesFromBuffer(boneList, skelmodel, bone);

    for (i = 0; i < numBones; i++) {
        bone[i]->m_controller = NULL;
        bone[i]->m_isDirty    = true;
    }

    // process the rot channel
    localChannelNum = animData->channelList.GetLocalFromGlobal(bone[boneNum]->GetChannelIndex(1));
    if (localChannelNum >= 0) {
        skanChannelHdr *channel = &animData->ary_channels[localChannelNum];

        for (i = 0; i < channel->nFramesInChannel; i++) {
            skanGameFrame *pFrame = &channel->ary_frames[i];

            frame.nFrameNum = pFrame->nFrameNum;
            VectorClear(frame.pos);
            QuatToAngles(pFrame->pChannelData, frame.rot);

            outFrames.AddObject(frame);
        }
    }

    if (bone[i]->GetChannelIndex(0) != bone[i]->GetChannelIndex(1)) {
        // process the pos channel
        localChannelNum = animData->channelList.GetLocalFromGlobal(bone[boneNum]->GetChannelIndex(0));
        if (localChannelNum >= 0) {
            skanChannelHdr *channel = &animData->ary_channels[localChannelNum];

            for (i = 0; i < channel->nFramesInChannel; i++) {
                skanGameFrame *pFrame    = &channel->ary_frames[i];
                skanAnimFrame *pOutFrame = &outFrames[i];

                VectorCopy(pFrame->pChannelData, pOutFrame->pos);
            }
        }
    }
}

static inline void CopySkelMat4ToBoneCache(const SkelMat4& src, skelBoneCache_t& dst)
{
    VectorCopy(src[3], dst.offset);
    dst.offset[3]    = 0.0f;
    dst.matrix[0][0] = src[0][0];
    dst.matrix[0][1] = src[0][1];
    dst.matrix[0][2] = src[0][2];
    dst.matrix[0][3] = 0.0f;
    dst.matrix[1][0] = src[1][0];
    dst.matrix[1][1] = src[1][1];
    dst.matrix[1][2] = src[1][2];
    dst.matrix[1][3] = 0.0f;
    dst.matrix[2][0] = src[2][0];
    dst.matrix[2][1] = src[2][1];
    dst.matrix[2][2] = src[2][2];
    dst.matrix[2][3] = 0.0f;
}

void SkeletorGetAnimFrame2(
    skelHeaderGame_t         *skelmodel,
    skelChannelList_c        *boneList,
    skelBoneCache_t          *bones,
    skelAnimStoreFrameList_c *frameList,
    float                    *radius,
    vec3_t                   *mins,
    vec3_t                   *maxes
)
{
    int             numBones;
    skelBone_Base  *boneStack[MAX_GLOBAL_FROM_LOCAL];
    skelBone_Base **bone;
    int             i;

    numBones = skelmodel->numBones;

    if (numBones > MAX_GLOBAL_FROM_LOCAL) {
        bone = (skelBone_Base **)Skel_Alloc(sizeof(skelBone_Base *) * numBones);
    } else {
        bone = boneStack;
    }
    if (numBones > 0) {
        memset(bone, 0, sizeof(skelBone_Base *) * numBones);
    }

    SkeletorLoadBonesFromBuffer(boneList, skelmodel, bone);

    for (i = 0; i < numBones; i++) {
        bone[i]->m_controller = NULL;
        bone[i]->m_isDirty    = true;
    }

    for (i = 0; i < numBones; i++) {
        CopySkelMat4ToBoneCache(bone[i]->GetTransform(frameList), bones[i]);
    }

    for (i = 0; i < numBones; i++) {
        delete bone[i];
    }

    if (bone != boneStack) {
        Skel_Free(bone);
    }

    if (radius) {
        *radius = 0.0f;
    }

    if (mins || maxes) {
        for (i = 0; i < 3; i++) {
            if (mins) {
                (*mins)[i] = 0.0f;
            }
            if (maxes) {
                (*maxes)[i] = 0.0f;
            }
        }
    }
}

void SkeletorGetAnimFrame(
    skelHeaderGame_t         *skelmodel,
    skelAnimDataGameHeader_t *animData,
    skelChannelList_c        *boneList,
    skelBoneCache_t          *bones,
    int                       frame,
    float                    *radius,
    vec3_t                   *mins,
    vec3_t                   *maxes
)
{
    int                      numBones;
    skelBone_Base           *boneStack[MAX_GLOBAL_FROM_LOCAL];
    skelBone_Base          **bone;
    int                      i;
    skelAnimStoreFrameList_c frameList;

    numBones = skelmodel->numBones;

    if (!animData) {
        const SkelMat4 identity;
        for (i = 0; i < numBones; i++) {
            CopySkelMat4ToBoneCache(identity, bones[i]);
        }

        if (radius) {
            *radius = 0.0f;
        }

        if (mins || maxes) {
            for (i = 0; i < 3; i++) {
                if (mins) {
                    (*mins)[i] = 0.0f;
                }
                if (maxes) {
                    (*maxes)[i] = 0.0f;
                }
            }
        }
        return;
    }

    frameList.actionWeight = 1.0f;

    if (!animData->bHasDelta) {
        frameList.numMovementFrames = 0;
        frameList.numActionFrames   = 1;

        frameList.m_blendInfo[MAX_SKEL_BLEND_MOVEMENT_FRAMES].weight         = 1.0f;
        frameList.m_blendInfo[MAX_SKEL_BLEND_MOVEMENT_FRAMES].pAnimationData = animData;
        frameList.m_blendInfo[MAX_SKEL_BLEND_MOVEMENT_FRAMES].frame          = frame;
    } else {
        frameList.numMovementFrames             = 1;
        frameList.numActionFrames               = 0;
        frameList.m_blendInfo[0].weight         = 1.0f;
        frameList.m_blendInfo[0].pAnimationData = animData;
        frameList.m_blendInfo[0].frame          = frame;
    }

    if (numBones > MAX_GLOBAL_FROM_LOCAL) {
        bone = (skelBone_Base **)Skel_Alloc(sizeof(skelBone_Base *) * numBones);
    } else {
        bone = boneStack;
    }
    if (numBones > 0) {
        memset(bone, 0, sizeof(skelBone_Base *) * numBones);
    }

    SkeletorLoadBonesFromBuffer(boneList, skelmodel, bone);

    for (i = 0; i < numBones; i++) {
        bone[i]->m_controller = NULL;
        bone[i]->m_isDirty    = true;
    }

    for (i = 0; i < numBones; i++) {
        CopySkelMat4ToBoneCache(bone[i]->GetTransform(&frameList), bones[i]);
    }

    for (i = 0; i < numBones; i++) {
        delete bone[i];
    }

    if (bone != boneStack) {
        Skel_Free(bone);
    }

    if (radius) {
        *radius = animData->m_frame ? animData->m_frame->radius : 0.0f;
    }

    if (mins || maxes) {
        for (i = 0; i < 3; i++) {
            if (mins) {
                (*mins)[i] = animData->bounds[0][i];
            }
            if (maxes) {
                (*maxes)[i] = animData->bounds[1][i];
            }
        }
    }
}

void TIKI_GetSkelAnimFrameInternal2(
    dtiki_t                  *tiki,
    skelBoneCache_t          *bones,
    skelAnimStoreFrameList_c *frameList,
    float                    *radius,
    vec3_t                   *mins,
    vec3_t                   *maxes
)
{
    int               numBones;
    skelBone_Base    *boneStack[MAX_GLOBAL_FROM_LOCAL];
    skelBone_Base   **bone;
    int               i;
    skelHeaderGame_t *skelmodel;

    numBones = tiki->m_boneList.NumChannels();

    if (numBones > MAX_GLOBAL_FROM_LOCAL) {
        bone = (skelBone_Base **)Skel_Alloc(sizeof(skelBone_Base *) * numBones);
    } else {
        bone = boneStack;
    }
    if (numBones > 0) {
        memset(bone, 0, sizeof(skelBone_Base *) * numBones);
    }

    for (i = 0; i < tiki->numMeshes; i++) {
        skelmodel = TIKI_GetSkel(tiki->mesh[i]);
        SkeletorLoadBonesFromBuffer(&tiki->m_boneList, skelmodel, bone);
    }

    for (i = 0; i < numBones; i++) {
        bone[i]->m_controller = NULL;
        bone[i]->m_isDirty    = true;
    }

    for (i = 0; i < numBones; i++) {
        CopySkelMat4ToBoneCache(bone[i]->GetTransform(frameList), bones[i]);
    }

    for (i = 0; i < numBones; i++) {
        delete bone[i];
    }

    if (bone != boneStack) {
        Skel_Free(bone);
    }

    if (radius) {
        *radius = 0.0f;
    }

    if (mins && maxes) {
        for (i = 0; i < 3; i++) {
            (*mins)[i]  = 0.0f;
            (*maxes)[i] = 0.0f;
        }
    }
}

void TIKI_GetSkelAnimFrameInternal(
    dtiki_t                  *tiki,
    skelBoneCache_t          *bones,
    skelAnimDataGameHeader_t *animData,
    int                       frame,
    float                    *radius,
    vec3_t                   *mins,
    vec3_t                   *maxes
)
{
    int                      numBones;
    skelBone_Base           *boneStack[MAX_GLOBAL_FROM_LOCAL];
    skelBone_Base          **bone;
    int                      i;
    skelAnimStoreFrameList_c frameList;
    skelHeaderGame_t        *skelmodel;

    frameList.actionWeight = animData ? 1.0f : 0.0f;
    if (!animData || !animData->bHasDelta) {
        frameList.numMovementFrames = 0;
        frameList.numActionFrames   = 1;

        frameList.m_blendInfo[MAX_SKEL_BLEND_MOVEMENT_FRAMES].weight         = 1.0f;
        frameList.m_blendInfo[MAX_SKEL_BLEND_MOVEMENT_FRAMES].pAnimationData = animData;
        frameList.m_blendInfo[MAX_SKEL_BLEND_MOVEMENT_FRAMES].frame          = frame;
    } else {
        frameList.numMovementFrames             = 1;
        frameList.numActionFrames               = 0;
        frameList.m_blendInfo[0].weight         = 1.0f;
        frameList.m_blendInfo[0].pAnimationData = animData;
        frameList.m_blendInfo[0].frame          = frame;
    }
    numBones = tiki->m_boneList.NumChannels();

    if (numBones > MAX_GLOBAL_FROM_LOCAL) {
        bone = (skelBone_Base **)Skel_Alloc(sizeof(skelBone_Base *) * numBones);
    } else {
        bone = boneStack;
    }
    if (numBones > 0) {
        memset(bone, 0, sizeof(skelBone_Base *) * numBones);
    }

    for (i = 0; i < tiki->numMeshes; i++) {
        skelmodel = TIKI_GetSkel(tiki->mesh[i]);
        SkeletorLoadBonesFromBuffer(&tiki->m_boneList, skelmodel, bone);
    }

    for (i = 0; i < numBones; i++) {
        bone[i]->m_controller = NULL;
        bone[i]->m_isDirty    = true;
    }

    for (i = 0; i < numBones; i++) {
        CopySkelMat4ToBoneCache(bone[i]->GetTransform(&frameList), bones[i]);
    }

    for (i = 0; i < numBones; i++) {
        delete bone[i];
    }

    if (bone != boneStack) {
        Skel_Free(bone);
    }

    if (animData) {
        if (radius) {
            *radius = animData->m_frame ? animData->m_frame->radius : 0.0f;
        }

        if (mins && maxes) {
            for (i = 0; i < 3; i++) {
                (*mins)[i]  = animData->bounds[0][i];
                (*maxes)[i] = animData->bounds[1][i];
            }
        }
    } else {
        if (radius) {
            *radius = 0.0f;
        }

        if (mins && maxes) {
            for (i = 0; i < 3; i++) {
                (*mins)[i]  = 0.0f;
                (*maxes)[i] = 0.0f;
            }
        }
    }
}

void TIKI_GetSkelAnimFrame2(
    dtiki_t *tiki, skelBoneCache_t *bones, int anim, int frame, float *radius, vec3_t *mins, vec3_t *maxes
)
{
    short                    *aliases;
    skelAnimDataGameHeader_t *animData;

    aliases = tiki->a->m_aliases;
    if (*aliases == -1) {
        SKEL_Warning(
            "TIKI_GetSkelAnimFrame: Bad anim in static model %s, couldn't generate pose properly.\n", tiki->name
        );
        return;
    }

    animData = SkeletorCacheGetData(aliases[anim]);

    TIKI_GetSkelAnimFrameInternal(tiki, bones, animData, frame, radius, mins, maxes);
}

void TIKI_GetSkelAnimFrame(dtiki_t *tiki, skelBoneCache_t *bones, float *radius, vec3_t *mins, vec3_t *maxes)
{
    TIKI_GetSkelAnimFrame2(tiki, bones, 0, 0, radius, mins, maxes);
}

void skeletor_c::GetFrame(skelAnimFrame_t *newFrame)
{
    int boneNum;
    int numBones;

    numBones = m_Tiki->m_boneList.NumChannels();

    for (boneNum = 0; boneNum < numBones; boneNum++) {
        newFrame->bones[boneNum] = GetBoneFrame(boneNum);
    }

    newFrame->bounds[0] = m_frameBounds[0];
    newFrame->bounds[1] = m_frameBounds[1];
    newFrame->radius    = m_frameRadius;
}

SkelMat4& skeletor_c::GetBoneFrame(int boneIndex) const
{
    return m_bone[boneIndex]->GetTransform(&m_frameList);
}

bool skeletor_c::IsBoneOnGround(int boneIndex, float threshold)
{
    return GetBoneFrame(boneIndex).val[3][2] < threshold;
}

float skeletor_c::GetRadius()
{
    return m_frameRadius;
}

float skeletor_c::GetCentroidRadius(float *centroid)
{
    centroid[0] = (m_frameBounds[0][0] + m_frameBounds[1][0]) * 0.5f;
    centroid[1] = (m_frameBounds[0][1] + m_frameBounds[1][1]) * 0.5f;
    centroid[2] = (m_frameBounds[0][2] + m_frameBounds[1][2]) * 0.5f;
    return m_frameRadius;
}

int skeletor_c::GetMorphWeightFrame(int index, float time, int *data)
{
    return GetMorphWeightFrame(data);
}

static inline float DecodeFrameValueInline(const skanChannelHdr *channelFrames, int desiredFrameNum)
{
    if (!channelFrames || !channelFrames->ary_frames || channelFrames->nFramesInChannel <= 0) {
        return 0.0f;
    }

    const int        nFrames   = channelFrames->nFramesInChannel;
    constexpr size_t frameSize = sizeof(skanGameFrame) - sizeof(skanGameFrame::pChannelData) + sizeof(float);
    const byte      *base      = reinterpret_cast<const byte *>(channelFrames->ary_frames);

    int i;
    if (nFrames <= 8) {
        const byte *ptr = base;
        for (i = 0; i < nFrames; i++, ptr += frameSize) {
            if (static_cast<int>(reinterpret_cast<const skanGameFrame *>(ptr)->nFrameNum) >= desiredFrameNum) {
                break;
            }
        }
    } else {
        int lo = 0;
        int hi = nFrames;
        while (lo < hi) {
            const int            mid = lo + ((hi - lo) >> 1);
            const skanGameFrame *f =
                reinterpret_cast<const skanGameFrame *>(base + static_cast<size_t>(mid) * frameSize);
            const bool lt = static_cast<int>(f->nFrameNum) < desiredFrameNum;
            lo            = lt ? (mid + 1) : lo;
            hi            = lt ? hi : mid;
        }
        i = lo;
    }

    const skanGameFrame *found;
    if (i == nFrames) {
        found = reinterpret_cast<const skanGameFrame *>(base + static_cast<size_t>(nFrames - 1) * frameSize);
    } else {
        found = reinterpret_cast<const skanGameFrame *>(base + static_cast<size_t>(i) * frameSize);
        if (static_cast<int>(found->nFrameNum) > desiredFrameNum) {
            const int prev = static_cast<int>(found->nPrevFrameIndex);
            if (prev < 0 || prev >= nFrames) {
                return 0.0f;
            }
            found = reinterpret_cast<const skanGameFrame *>(base + static_cast<size_t>(prev) * frameSize);
        }
    }

    return found->pChannelData[0];
}

float DecodeFrameValue(skanChannelHdr *channelFrames, int desiredFrameNum)
{
    return DecodeFrameValueInline(channelFrames, desiredFrameNum);
}

int skeletor_c::GetMorphWeightFrame(int *data)
{
    int   numTargets;
    int   animChannelNum;
    int   blendNum;
    float weight;
    int   modelChannelNum;
    float channelData;

    numTargets = static_cast<int>(m_morphChannels.size());

    // A null destination queries the complete range before the renderer reserves it.
    if (!data || !numTargets) {
        return numTargets;
    }

    memset(data, 0, sizeof(*data) * numTargets);

    for (blendNum = 0; blendNum < m_frameList.numMovementFrames; blendNum++) {
        const skanBlendInfo& blendInfo = m_frameList.m_blendInfo[blendNum];
        weight                         = blendInfo.weight;

        if (weight >= 0.001f) {
            for (modelChannelNum = 0; modelChannelNum < numTargets; modelChannelNum++) {
                animChannelNum = m_morphChannels[modelChannelNum];
                animChannelNum = blendInfo.pAnimationData->channelList.LocalChannel(animChannelNum);

                if (animChannelNum >= 0) {
                    channelData =
                        DecodeFrameValueInline(&blendInfo.pAnimationData->ary_channels[animChannelNum], blendInfo.frame);
                    data[modelChannelNum] += (int)(channelData * weight);
                }
            }
        }
    }

    for (blendNum = 0; blendNum < m_frameList.numActionFrames; blendNum++) {
        const skanBlendInfo& blendInfo = m_frameList.m_blendInfo[blendNum + MAX_SKEL_BLEND_MOVEMENT_FRAMES];
        weight                         = blendInfo.weight;

        if (weight >= 0.001f) {
            for (modelChannelNum = 0; modelChannelNum < numTargets; modelChannelNum++) {
                animChannelNum = m_morphChannels[modelChannelNum];
                animChannelNum = blendInfo.pAnimationData->channelList.LocalChannel(animChannelNum);

                if (animChannelNum >= 0) {
                    channelData =
                        DecodeFrameValueInline(&blendInfo.pAnimationData->ary_channels[animChannelNum], blendInfo.frame);
                    data[modelChannelNum] += (int)(channelData * weight);
                }
            }
        }
    }

    if (m_headBoneIndex >= 0 && !VectorCompareEpsilon(m_eyeTargetPos, vec3_origin, EPSILON)) {
        SkelVec3        lookPos    = m_eyeTargetPos;
        const SkelMat4& headOrient = GetBoneFrame(m_headBoneIndex);
        SkelMat4        invHeadOrient;
        invHeadOrient.TransposeRotOf(headOrient);

        const SkelVec3 temp = lookPos;
        for (int axis = 0; axis < 3; ++axis) {
            lookPos[axis] = temp[0] * invHeadOrient[0][axis] + temp[1] * invHeadOrient[1][axis]
                          + temp[2] * invHeadOrient[2][axis];
        }

        if (m_targetLookLeft >= 0 && m_targetLookRight >= 0 && m_targetLookUp >= 0 && m_targetLookDown >= 0) {
            float lookLeftAmount = lookPos[2] * 100 + data[m_targetLookLeft] - data[m_targetLookRight];
            float lookUpAmount   = lookPos[0] * 100 + data[m_targetLookUp] - data[m_targetLookDown];

            if (lookLeftAmount > 0.0) {
                if (lookLeftAmount > 100.0) {
                    lookLeftAmount = 100.0;
                }

                data[m_targetLookLeft]  = lookLeftAmount;
                data[m_targetLookRight] = 0;
            } else {
                if (lookLeftAmount < -100.0) {
                    lookLeftAmount = -100.0;
                }

                data[m_targetLookLeft]  = 0;
                data[m_targetLookRight] = -lookLeftAmount;
            }

            if (lookUpAmount > 0.0) {
                if (lookUpAmount > 100.0) {
                    lookUpAmount = 100.0;
                }

                data[m_targetLookUp]   = lookUpAmount;
                data[m_targetLookDown] = 0;
            } else {
                if (lookUpAmount < -133.0) {
                    lookUpAmount = -133.0;
                }

                data[m_targetLookUp]   = 0.0;
                data[m_targetLookDown] = (-lookUpAmount * 0.75);
            }
        }
    }

    // check for blink
    if (m_targetBlink >= 0) {
        int sysMilliseconds;
        int blinkAmount;

        sysMilliseconds = Sys_Milliseconds();

        const int elapsed = static_cast<int>(static_cast<unsigned>(sysMilliseconds) - static_cast<unsigned>(m_timeNextBlink));
        if (elapsed > 0) {
            if (elapsed <= 250) {
                blinkAmount = elapsed;

                if (blinkAmount > 100) {
                    blinkAmount = 250 - blinkAmount;

                    if (blinkAmount > 100) {
                        blinkAmount = 100;
                    }
                }

                if (data[m_targetBlink] < blinkAmount) {
                    data[m_targetBlink] = blinkAmount;
                }
            } else {
                m_timeNextBlink = static_cast<int>(static_cast<unsigned>(sysMilliseconds) + (rand() & 32767) / 5 - 1000);
            }
        }
    }

    return numTargets;
}

void skeletor_c::SetEyeTargetPos(const float *pEyeTargetPos)
{
    VectorCopy(pEyeTargetPos, m_eyeTargetPos);
}

int skeletor_c::GetBoneParent(int boneIndex)
{
    int            iBoneNum;
    skelBone_Base *pBoneParent = m_bone[boneIndex]->Parent();

    for (iBoneNum = 0; iBoneNum < m_Tiki->m_boneList.NumChannels(); iBoneNum++) {
        if (m_bone[iBoneNum] == pBoneParent) {
            return iBoneNum;
        }
    }

    return -1;
    //return m_bone[ boneIndex ] - m_bone[ boneIndex ]->Parent();
}

const char *dtiki_s::GetBoneNameFromNum(int num) const
{
    return m_boneList.ChannelName(&skeletor_c::m_boneNames, num);
}

int dtiki_s::GetBoneNumFromName(const char *name)
{
    int iGlobalChannel;

    iGlobalChannel = skeletor_c::m_boneNames.FindNameLookup(name);

    if (iGlobalChannel < 0) {
        return -1;
    }

    return m_boneList.LocalChannel(iGlobalChannel);
}
