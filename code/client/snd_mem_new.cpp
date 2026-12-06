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

#include "snd_local.h"
#include "cl_ui.h"

#include "snd_codec.h"

qboolean S_LoadMP3(const char *fileName, sfx_t *sfx);

// Alias points use file frames. Keep the source rate with its registry slot
// until the resident OpenAL buffer is created (or recreated).
static int downsampledSourceRate[MAX_SFX];

int S_ResidentLoopFrame(const sfx_t *sfx, int frame)
{
    const int sourceRate = downsampledSourceRate[sfx - s_knownSfx];
    if (!sourceRate || frame < 0)
        return frame;

    // The phase accumulator emits floor(input frames * output rate / input rate).
    return (int)((int64_t)frame * (int)sfx->info.rate / sourceRate);
}

/*
==============
S_LoadSound
==============
*/
qboolean S_LoadSound(const char *fileName, sfx_t *sfx, int streamed, qboolean force_load)
{

    char         tempName[MAX_RES_NAME + 1];
    int          realKhz;

    if (!fileName || !sfx) {
        return qfalse;
    }

    downsampledSourceRate[sfx - s_knownSfx] = 0;
    if (fileName[0] == '*') {
        return qfalse;
    }

    if (streamed) {
        if (sfx->data) {
            Z_Free(sfx->data);
            sfx->data = NULL;
        }
        sfx->length = 5000;
        sfx->width  = 1;
        sfx->iFlags &= ~SFX_FLAG_DEFERRED;
        sfx->iFlags |= SFX_FLAG_STREAMED;
        sfx->time_length = 5000.0;
        sfx->data        = NULL;
        return qtrue;
    }

    if (sfx->data) {
        sfx->iFlags &= ~SFX_FLAG_DEFERRED;
        return qtrue;
    }

    if (clc.state != CA_LOADING && !force_load) {
        Com_Printf("**************S_LoadSound: %s\n", fileName);
    }

    if (strstr(fileName, ".mp3")) {
        return S_LoadMP3(fileName, sfx);
    }

    snd_stream_t *stream = S_WAV_CodecOpenStream(fileName);
    if (!stream) {
        return qfalse;
    }
    const snd_info_t pcm = stream->info;
    if (pcm.channels != 1) {
        S_WAV_CodecCloseStream(stream);
        Com_Printf("%s is a stereo wav file\n", fileName);
        return qfalse;
    }
    sfx->data = (byte *)Z_TagMalloc(pcm.size, TAG_SOUND);
    const int bytes = S_WAV_CodecReadStream(stream, pcm.size, sfx->data);
    S_WAV_CodecCloseStream(stream);
    if (bytes != pcm.size) {
        Z_Free(sfx->data);
        sfx->data = NULL;
        return qfalse;
    }

    sfx->info = {};
    sfx->info.format = pcm.width == 0.5f ? 17 : 1;
    sfx->info.channels = pcm.channels;
    sfx->info.rate = pcm.rate;
    sfx->info.width = pcm.width;
    sfx->info.samples = pcm.samples;
    sfx->info.dataalign = pcm.dataalign;
    sfx->info.datasize = pcm.size;

    switch (s_khz->integer) {
    case 11:
        realKhz = 11025;
        break;
    case 22:
    default:
        realKhz = 22050;
        break;
    case 44:
        realKhz = 44100;
        break;
    }

    if (sfx->info.format == 1 && realKhz < pcm.rate) {
        // Downsample mono PCM in place. The write cursor never passes the input.
        int samples = 0;
        int64_t phase = 0;
        const int width = (int)pcm.width;
        for (int i = 0; i < pcm.samples; ++i) {
            phase += realKhz;
            if (phase >= pcm.rate) {
                phase -= pcm.rate;
                memmove(sfx->data + samples++ * width, sfx->data + i * width, width);
            }
        }
        if (samples > 0) {
            downsampledSourceRate[sfx - s_knownSfx] = pcm.rate;
            sfx->info.samples = samples;
            sfx->info.rate = realKhz;
            sfx->info.datasize = samples * width;
        }
    }

    sfx->length      = sfx->info.samples;
    sfx->width       = sfx->info.width;
    sfx->time_length = sfx->info.samples / sfx->info.rate * 1000.f;
    sfx->iFlags &= ~SFX_FLAG_DEFERRED;

    if (sfx->iFlags & SFX_FLAG_STREAMED) {
        Z_Free(sfx->data);
        sfx->data = NULL;
    }

    Com_sprintf(tempName, sizeof(tempName), "k%s", fileName);
    UI_LoadResource(tempName);

    if (strstr(fileName, "sound/null.wav")) {
        sfx->iFlags |= SFX_FLAG_NULL;
        return qtrue;
    }

    return qtrue;
}

/*
==============
S_LoadMP3
==============
*/
qboolean S_LoadMP3(const char *fileName, sfx_t *sfx)
{
    snd_info_t info = {};
    void      *pcm  = S_CodecLoad(fileName, &info);
    if (!pcm) {
        return qfalse;
    }

    if (info.rate <= 0 || info.size <= 0 || info.samples <= 0 || (info.channels != 1 && info.channels != 2)) {
        Hunk_FreeTempMemory(pcm);
        return qfalse;
    }

    sfx->data = (byte *)Z_TagMalloc(info.size, TAG_SOUND);
    memcpy(sfx->data, pcm, info.size);
    Hunk_FreeTempMemory(pcm);

    sfx->info           = {};
    sfx->info.format    = 1;
    sfx->info.channels  = info.channels;
    sfx->info.rate      = (float)info.rate;
    sfx->info.width     = info.width;
    sfx->info.samples   = info.samples;
    sfx->info.dataofs   = 0;
    sfx->info.datasize  = info.size;
    sfx->info.dataalign = 1;

    sfx->length      = info.samples;
    sfx->width       = (int)info.width;
    sfx->time_length = (float)info.samples / (float)info.rate * 1000.f;
    sfx->iFlags &= ~SFX_FLAG_DEFERRED;
    sfx->iFlags |= SFX_FLAG_MP3;

    return qtrue;
}
