/*
===========================================================================
Copyright (C) 1999-2005 Id Software, Inc.
Copyright (C) 2005 Stuart Dalton (badcdev@gmail.com)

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

#include <limits.h>
#include <stdint.h>
#include "client.h"
#include "snd_codec.h"
#ifdef USE_RUST_CORE
#include "mohaa_rust_audio.h"
#endif

/*
=================
S_ByteSwapRawSamples
=================
*/
static void S_ByteSwapRawSamples( int samples, int width, int s_channels, const byte *data ) {
	int		i;

	if ( width != 2 ) {
		return;
	}
	if ( LittleShort( 256 ) == 256 ) {
		return;
	}

	if ( s_channels == 2 ) {
		samples <<= 1;
	}
	for ( i = 0 ; i < samples ; i++ ) {
		((short *)data)[i] = LittleShort( ((short *)data)[i] );
	}
}

#ifdef USE_RUST_CORE
/*
=================
S_ReadRIFFHeader
=================
*/
static qboolean S_ReadRIFFHeader(fileHandle_t file, int length, snd_info_t *info)
{
    mohaa_wav_scanner scan;
    byte buf[60];
    uint32_t read_len = 0, skip_len = 0;

    if (mohaa_audio_wav_scanner_init(&scan, length, &read_len, &skip_len) != 0)
        return qfalse;

    while (read_len > 0) {
        if (skip_len > 0 && FS_Seek(file, (long)skip_len, FS_SEEK_CUR) < 0)
            return qfalse;
        if (read_len > sizeof(buf) || FS_Read(buf, read_len, file) != read_len)
            return qfalse;
        if (mohaa_audio_wav_scanner_step(&scan, buf, read_len, &read_len, &skip_len) != 0)
            return qfalse;
    }
    if (skip_len != 0)
        return qfalse;

    info->rate = scan.info.rate;
    info->channels = scan.info.channels;
    info->width = scan.info.bits / 8.0f;
    info->dataalign = scan.info.dataalign;
    info->dataofs = 0;
    info->size = scan.info.size;
    info->samples = scan.info.samples;
    return qtrue;
}
#else
static unsigned WAV_U16(const byte *p) {
    return p[0] | ((unsigned)p[1] << 8);
}

static unsigned WAV_U32(const byte *p) {
    return WAV_U16(p) | (WAV_U16(p + 2) << 16);
}

/*
=================
S_ReadRIFFHeader
=================
*/
static qboolean S_ReadRIFFHeader(fileHandle_t file, int length, snd_info_t *info)
{
    byte header[20];
    unsigned remaining, align = 0, frames = 0;
    if (length < 12 || FS_Read(header, 12, file) != 12 ||
        memcmp(header, "RIFF", 4) || memcmp(header + 8, "WAVE", 4))
        return qfalse;

    remaining = WAV_U32(header + 4);
    if (remaining < 4)
        return qfalse;
    if (remaining > (unsigned)length - 8)
        remaining = (unsigned)length - 8;
    remaining -= 4;
    while (remaining >= 8 && FS_Read(header, 8, file) == 8) {
        unsigned size = WAV_U32(header + 4), consumed = 0;
        remaining -= 8;
        if (size > remaining)
            return qfalse;
        if (!memcmp(header, "fmt ", 4)) {
            unsigned codec, bits, rate, channels;
            consumed = size < sizeof(header) ? size : sizeof(header);
            if (align || consumed < 16 || FS_Read(header, consumed, file) != consumed)
                return qfalse;
            codec = WAV_U16(header);
            channels = WAV_U16(header + 2);
            rate = WAV_U32(header + 4);
            align = WAV_U16(header + 12);
            bits = WAV_U16(header + 14);
            if ((channels != 1 && channels != 2) || !rate || rate > INT_MAX || !align)
                return qfalse;
            frames = 1;
            if (codec == 1) {
                if ((bits != 8 && bits != 16) || align != channels * bits / 8 ||
                    (uint64_t)rate * align != WAV_U32(header + 8))
                    return qfalse;
            } else if (codec == 17 && bits == 4 && consumed >= 20 &&
                       WAV_U16(header + 16) >= 2 && WAV_U16(header + 16) <= size - 18 &&
                       align >= channels * 4 && align % (channels * 4) == 0) {
                frames = 1 + (align / channels - 4) * 2;
                if (frames != WAV_U16(header + 18))
                    return qfalse;
            } else {
                return qfalse;
            }
            info->rate = rate;
            info->channels = channels;
            info->width = bits / 8.f;
            info->dataalign = frames;
            info->dataofs = 0;
        } else if (!memcmp(header, "data", 4)) {
            if (!align || !size || size % align || (uint64_t)(size / align) * frames > INT_MAX)
                return qfalse;
            info->size = size;
            info->samples = size / align * frames;
            return qtrue;
        }
        size += size & 1;
        if (size > remaining || (size > consumed && FS_Seek(file, size - consumed, FS_SEEK_CUR) < 0))
            return qfalse;
        remaining -= size;
    }
    return qfalse;
}
#endif

// WAV codec
snd_codec_t wav_codec =
{
	"wav",
	S_WAV_CodecLoad,
	S_WAV_CodecOpenStream,
	S_WAV_CodecReadStream,
	S_WAV_CodecCloseStream,
	NULL
};

/*
=================
S_WAV_CodecLoad
=================
*/
void *S_WAV_CodecLoad(const char *filename, snd_info_t *info)
{
	fileHandle_t file;
	void *buffer;

	// Try to open the file
	int length = FS_FOpenFileRead(filename, &file, qtrue, qtrue);
	if(!file)
	{
		return NULL;
	}

	// Read the RIFF header
	if(!S_ReadRIFFHeader(file, length, info))
	{
		FS_FCloseFile(file);
		Com_Printf( S_COLOR_RED "ERROR: Incorrect/unsupported format in \"%s\"\n",
				filename);
		return NULL;
	}

	// Allocate some memory
	buffer = Hunk_AllocateTempMemory(info->size);
	if(!buffer)
	{
		FS_FCloseFile(file);
		Com_Printf( S_COLOR_RED "ERROR: Out of memory reading \"%s\"\n",
				filename);
		return NULL;
	}

	// Read, byteswap
	if (FS_Read(buffer, info->size, file) != (size_t)info->size) {
		Hunk_FreeTempMemory(buffer);
		FS_FCloseFile(file);
		return NULL;
	}
	S_ByteSwapRawSamples(info->samples, info->width, info->channels, (byte *)buffer);

	// Close and return
	FS_FCloseFile(file);
	return buffer;
}

/*
=================
S_WAV_CodecOpenStream
=================
*/
snd_stream_t *S_WAV_CodecOpenStream(const char *filename)
{
	snd_stream_t *rv;

	// Open
	rv = S_CodecUtilOpen(filename, &wav_codec);
	if(!rv)
		return NULL;

	// Read the RIFF header
	if(!S_ReadRIFFHeader(rv->file, rv->length, &rv->info))
	{
		S_CodecUtilClose(&rv);
		return NULL;
	}

	return rv;
}

/*
=================
S_WAV_CodecCloseStream
=================
*/
void S_WAV_CodecCloseStream(snd_stream_t *stream)
{
	S_CodecUtilClose(&stream);
}

/*
=================
S_WAV_CodecReadStream
=================
*/
int S_WAV_CodecReadStream(snd_stream_t *stream, int bytes, void *buffer)
{
	int remaining = stream->info.size - stream->pos;
	int samples;

	if(remaining <= 0 || bytes <= 0)
		return 0;
	if(bytes > remaining)
		bytes = remaining;
	bytes = (int)FS_Read(buffer, bytes, stream->file);
	if (bytes <= 0) return 0;
	stream->pos += bytes;
	samples = stream->info.width == 2 ? bytes / (2 * stream->info.channels) : 0;
	S_ByteSwapRawSamples(samples, stream->info.width, stream->info.channels, buffer);
	return bytes;
}
