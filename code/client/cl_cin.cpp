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

/*****************************************************************************
 * name:		cl_decoder().c
 *
 * desc:		video and cinematic playback
 *
 * $Archive: /MissionPack/code/client/cl_decoder().c $
 *
 * cl_glconfig.hwtype trtypes 3dfx/ragepro need 256x256
 *
 *****************************************************************************/

#include "client.h"
#include "../uilib/ui_public.h"
#include "snd_local.h"

#include "cl_ui.h"
#include <algorithm>

#define MAXSIZE				8
#define MINSIZE				4

#define DEFAULT_CIN_WIDTH	512
#define DEFAULT_CIN_HEIGHT	512

#define ROQ_QUAD			0x1000
#define ROQ_QUAD_INFO		0x1001
#define ROQ_CODEBOOK		0x1002
#define ROQ_QUAD_VQ			0x1011
#define ROQ_QUAD_JPEG		0x1012
#define ROQ_QUAD_HANG		0x1013
#define ROQ_PACKET			0x1030
#define ZA_SOUND_MONO		0x1020
#define ZA_SOUND_STEREO		0x1021

#define MAX_VIDEO_HANDLES	16


static void CL_FinishedCinematic();

/******************************************************************************
*
* Class:		trFMV
*
* Description:	RoQ/RnR manipulation routines
*				not entirely complete for first run
*
******************************************************************************/

static	long				ROQ_YY_tab[256];
static	long				ROQ_UB_tab[256];
static	long				ROQ_UG_tab[256];
static	long				ROQ_VG_tab[256];
static	long				ROQ_VR_tab[256];
typedef struct {
    unsigned int vq2[256][4], vq4[256][16], vq8[256][64];
    alignas(4) byte		linbuf[DEFAULT_CIN_WIDTH*DEFAULT_CIN_HEIGHT*4*2];
	byte				file[65536];
	short				sqrTable[256];
    short pcm[65536 * 2];

	int		mcomp[256];
	byte				*qStatus[2][32768];

	long				oldXOff, oldYOff, oldysize, oldxsize;
} cinematics_t;

typedef struct {
	cinematics_t *decoder;
	bool sidecar;
	connstate_t previousState;
	char				fileName[MAX_OSPATH];
	int					CIN_WIDTH, CIN_HEIGHT;
	int					xpos, ypos, width, height;
	qboolean			looping, holdAtEnd, dirty, alterGameState, silent, shader;
	fileHandle_t		iFile;
	e_status			status;

	long				RoQPlayed;
	long				ROQSize;

	long				onQuad;
	long				numQuads;
	long				samplesPerLine;

	long				screenDelta;

	long				samplesPerPixel;

	unsigned int		xsize, ysize;

	long				normalBuffer0;

	long				t[2];
	long				roqFPS;
	int					playonwalls;
	byte*				buf;
	long				drawX, drawY;

	long realTime;
	int64_t currTime;
} cin_cache;

static cin_cache cinTable[MAX_VIDEO_HANDLES];
static int currentHandle = -1;
static int CL_handle = -1;

static cinematics_t& decoder() { return *cinTable[currentHandle].decoder; }

void CIN_CloseAllVideos(void) {
	int		i;

	for ( i = 0 ; i < MAX_VIDEO_HANDLES ; i++ ) {
		if (cinTable[i].fileName[0] != 0 ) {
			CIN_StopCinematic(i);
		}
	}
}


static int CIN_HandleForVideo(void) {
	int		i;

	for ( i = 0 ; i < MAX_VIDEO_HANDLES ; i++ ) {
		if ( cinTable[i].fileName[0] == 0 ) {
			return i;
		}
	}
	Com_Error( ERR_DROP, "CIN_HandleForVideo: none free" );
	return -1;
}


extern "C" int Com_Milliseconds(void);

//-----------------------------------------------------------------------------
// RllSetupTable
//
// Allocates and initializes the square table.
//
// Parameters:	None
//
// Returns:		Nothing
//-----------------------------------------------------------------------------
static void RllSetupTable( void )
{
	int z;

	for (z=0;z<128;z++) {
		decoder().sqrTable[z] = (short)(z*z);
		decoder().sqrTable[z+128] = (short)(-decoder().sqrTable[z]);
	}
}



static void decodeAudio(const byte *input, unsigned frames, unsigned channels, unsigned flags)
{
    cinematics_t& cin = decoder();
    short left = channels == 1 ? (short)flags : (short)(flags & 0xff00);
    short right = (short)(flags << 8);
    for (unsigned i = 0; i < frames; ++i) {
        left = (short)(left + cin.sqrTable[*input++]);
        right = channels == 1 ? left : (short)(right + cin.sqrTable[*input++]);
        cin.pcm[i*2] = left;
        cin.pcm[i*2+1] = right;
    }
    S_QueueMoviePCM(currentHandle, frames, 2, cin.pcm);
}

static void move8_32( byte *src, byte *dst, int spl )
{
	int i;

	for(i = 0; i < 8; ++i)
	{
		memcpy(dst, src, 32);
		src += spl;
		dst += spl;
	}
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void move4_32( byte *src, byte *dst, int spl  )
{
	int i;

	for(i = 0; i < 4; ++i)
	{
		memcpy(dst, src, 16);
		src += spl;
		dst += spl;
	}
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void blit8_32( byte *src, byte *dst, int spl  )
{
	int i;

	for(i = 0; i < 8; ++i)
	{
		memcpy(dst, src, 32);
		src += 32;
		dst += spl;
	}
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/
static void blit4_32( byte *src, byte *dst, int spl  )
{
	int i;

	for(i = 0; i < 4; ++i)
	{
		memmove(dst, src, 16);
		src += 16;
		dst += spl;
	}
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void blit2_32( byte *src, byte *dst, int spl  )
{
	memcpy(dst, src, 8);
	memcpy(dst+spl, src+8, 8);
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static bool moveQuad(byte *dst, byte code, int width, int stride)
{
    const cin_cache& video = cinTable[currentHandle];
    const long base = video.normalBuffer0 > 0 ? video.screenDelta : 0;
    const long offset = dst - decoder().linbuf + decoder().mcomp[code] - base;
    if (offset < 0 || offset % stride + width * 4 > stride ||
        offset + (width - 1) * stride + width * 4 > video.screenDelta)
        return false;
    byte *src = decoder().linbuf + base + offset;
    if (width == 8) move8_32(src, dst, stride);
    else move4_32(src, dst, stride);
    return true;
}

static bool blitVQQuad32fs(byte **status, byte *data, const byte *end)
{
unsigned short	newd, celdata, code;
unsigned int	index, i;
int		spl;

	newd	= 0;
	celdata = 0;
	index	= 0;
	
        spl = cinTable[currentHandle].samplesPerLine;
        
	do {
		if (!newd) { 
			newd = 7;
			if (end - data < 2) return false;
			celdata = data[0] + data[1]*256;
			data += 2;
		} else {
			newd--;
		}

		code = (unsigned short)(celdata&0xc000); 
		celdata <<= 2;
		
		switch (code) {
			case	0x8000:													// vq code
				if (data == end) return false;
				blit8_32( (byte *)&decoder().vq8[*data], status[index], spl );
				data++;
				index += 5;
				break;
			case	0xc000:													// drop
				index++;													// skip 8x8
				for(i=0;i<4;i++) {
					if (!newd) { 
						newd = 7;
						if (end - data < 2) return false;
						celdata = data[0] + data[1]*256;
						data += 2;
					} else {
						newd--;
					}
						
					code = (unsigned short)(celdata&0xc000); celdata <<= 2; 

					switch (code) {											// code in top two bits of code
						case	0x8000:										// 4x4 vq code
							if (data == end) return false;
							blit4_32( (byte *)&decoder().vq4[*data], status[index], spl );
							data++;
							break;
						case	0xc000:										// 2x2 vq code
							if (data == end) return false;
							blit2_32( (byte *)&decoder().vq2[*data], status[index], spl );
							data++;
							if (data == end) return false;
							blit2_32( (byte *)&decoder().vq2[*data], status[index]+8, spl );
							data++;
							if (data == end) return false;
							blit2_32( (byte *)&decoder().vq2[*data], status[index]+spl*2, spl );
							data++;
							if (data == end) return false;
							blit2_32( (byte *)&decoder().vq2[*data], status[index]+spl*2+8, spl );
							data++;
							break;
						case	0x4000:										// motion compensation
							if (data == end || !moveQuad(status[index], *data, 4, spl)) return false;
							data++;
							break;
					}
					index++;
				}
				break;
			case	0x4000:													// motion compensation
				if (data == end || !moveQuad(status[index], *data, 8, spl)) return false;
				data++;
				index += 5;
				break;
			case	0x0000:
				index += 5;
				break;
		}
	} while ( status[index] != NULL );
	return true;
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void ROQ_GenYUVTables( void )
{
	float t_ub,t_vr,t_ug,t_vg;
	long i;

	t_ub = (1.77200f/2.0f) * (float)(1<<6) + 0.5f;
	t_vr = (1.40200f/2.0f) * (float)(1<<6) + 0.5f;
	t_ug = (0.34414f/2.0f) * (float)(1<<6) + 0.5f;
	t_vg = (0.71414f/2.0f) * (float)(1<<6) + 0.5f;
	for(i=0;i<256;i++) {
		float x = (float)(2 * i - 255);
	
		ROQ_UB_tab[i] = (long)( ( t_ub * x) + (1<<5));
		ROQ_VR_tab[i] = (long)( ( t_vr * x) + (1<<5));
		ROQ_UG_tab[i] = (long)( (-t_ug * x)		 );
		ROQ_VG_tab[i] = (long)( (-t_vg * x) + (1<<5));
		ROQ_YY_tab[i] = (long)( (i << 6) | (i >> 2) );
	}
}

static unsigned int yuv_to_rgb24( long y, long u, long v )
{ 
	long r,g,b,YY = (long)(ROQ_YY_tab[(y)]);

	r = (YY + ROQ_VR_tab[v]) >> 6;
	g = (YY + ROQ_UG_tab[u] + ROQ_VG_tab[v]) >> 6;
	b = (YY + ROQ_UB_tab[u]) >> 6;
	
	if (r<0) r = 0; if (g<0) g = 0; if (b<0) b = 0;
	if (r > 255) r = 255; if (g > 255) g = 255; if (b > 255) b = 255;
	
	return LittleLong ((r)|(g<<8)|(b<<16)|(255<<24));
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static bool decodeCodeBook(const byte *input, unsigned size, unsigned flags)
{
    auto& cin = decoder();
    unsigned two = flags >> 8;
    if (!two) two = 256;
    unsigned four = flags & 255;
    // Zero denotes either no large entries or a complete 256-entry book.
    if (!four && size == two * 6 + 256 * 4) four = 256;
    if (size != two * 6 + four * 4) return false;
    for (unsigned i = 0; i < two; ++i, input += 6) {
        for (unsigned j = 0; j < 4; ++j)
            cin.vq2[i][j] = yuv_to_rgb24(input[j], input[4], input[5]);
    }
    for (unsigned i = 0; i < four; ++i, input += 4) {
        for (unsigned y = 0; y < 4; ++y) {
            for (unsigned x = 0; x < 4; ++x) {
                auto pixel = cin.vq2[input[y/2*2 + x/2]][y%2*2 + x%2];
                cin.vq4[i][y*4+x] = pixel;
                unsigned dst = y*16 + x*2;
                cin.vq8[i][dst] = cin.vq8[i][dst+1] = pixel;
                cin.vq8[i][dst+8] = cin.vq8[i][dst+9] = pixel;
            }
        }
    }
    return true;
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void recurseQuad( long startX, long startY, long quadSize, long xOff, long yOff )
{
	byte *scroff;
	long bigx, bigy, lowx, lowy, useY;
	long offset;

	offset = cinTable[currentHandle].screenDelta;
	
	lowx = lowy = 0;
	bigx = cinTable[currentHandle].xsize;
	bigy = cinTable[currentHandle].ysize;

	if (bigx > cinTable[currentHandle].CIN_WIDTH) bigx = cinTable[currentHandle].CIN_WIDTH;
	if (bigy > cinTable[currentHandle].CIN_HEIGHT) bigy = cinTable[currentHandle].CIN_HEIGHT;

	if ( (startX >= lowx) && (startX+quadSize) <= (bigx) && (startY+quadSize) <= (bigy) && (startY >= lowy) && quadSize <= MAXSIZE) {
		useY = startY;
		scroff = decoder().linbuf + (useY+((cinTable[currentHandle].CIN_HEIGHT-bigy)>>1)+yOff)*(cinTable[currentHandle].samplesPerLine) + (((startX+xOff))*cinTable[currentHandle].samplesPerPixel);

		decoder().qStatus[0][cinTable[currentHandle].onQuad  ] = scroff;
		decoder().qStatus[1][cinTable[currentHandle].onQuad++] = scroff+offset;
	}

	if ( quadSize != MINSIZE ) {
		quadSize >>= 1;
		recurseQuad( startX,		  startY		  , quadSize, xOff, yOff );
		recurseQuad( startX+quadSize, startY		  , quadSize, xOff, yOff );
		recurseQuad( startX,		  startY+quadSize , quadSize, xOff, yOff );
		recurseQuad( startX+quadSize, startY+quadSize , quadSize, xOff, yOff );
	}
}


/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void setupQuad( long xOff, long yOff )
{
	long x, y;

	if (xOff == decoder().oldXOff && yOff == decoder().oldYOff &&
		(long)cinTable[currentHandle].ysize == decoder().oldysize &&
		(long)cinTable[currentHandle].xsize == decoder().oldxsize) {
		return;
	}

	decoder().oldXOff = xOff;
	decoder().oldYOff = yOff;
	decoder().oldysize = cinTable[currentHandle].ysize;
	decoder().oldxsize = cinTable[currentHandle].xsize;

	cinTable[currentHandle].onQuad = 0;

	for(y=0;y<(long)cinTable[currentHandle].ysize;y+=16) 
		for(x=0;x<(long)cinTable[currentHandle].xsize;x+=16) 
			recurseQuad( x, y, 16, xOff, yOff );

    const long count = cinTable[currentHandle].onQuad;
    decoder().qStatus[0][count] = decoder().qStatus[1][count] = nullptr;
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void readQuadInfo( byte *qData )
{
	if (currentHandle < 0) return;

	cinTable[currentHandle].xsize    = qData[0]+qData[1]*256;
	cinTable[currentHandle].ysize    = qData[2]+qData[3]*256;
	
	cinTable[currentHandle].CIN_HEIGHT = cinTable[currentHandle].ysize;
	cinTable[currentHandle].CIN_WIDTH  = cinTable[currentHandle].xsize;

	cinTable[currentHandle].samplesPerLine = cinTable[currentHandle].CIN_WIDTH*cinTable[currentHandle].samplesPerPixel;
	cinTable[currentHandle].screenDelta = cinTable[currentHandle].CIN_HEIGHT*cinTable[currentHandle].samplesPerLine;


	cinTable[currentHandle].t[0] = cinTable[currentHandle].screenDelta;
	cinTable[currentHandle].t[1] = -cinTable[currentHandle].screenDelta;

        cinTable[currentHandle].drawX = cinTable[currentHandle].CIN_WIDTH;
        cinTable[currentHandle].drawY = cinTable[currentHandle].CIN_HEIGHT;
        
	// rage pro is very slow at 512 wide textures, voodoo can't do it at all
	if ( cls.glconfig.hardwareType == GLHW_RAGEPRO || cls.glconfig.maxTextureSize <= 256) {
                if (cinTable[currentHandle].drawX>256) {
                        cinTable[currentHandle].drawX = 256;
                }
                if (cinTable[currentHandle].drawY>256) {
                        cinTable[currentHandle].drawY = 256;
                }
		if (cinTable[currentHandle].CIN_WIDTH != 256 || cinTable[currentHandle].CIN_HEIGHT != 256) {
			Com_Printf("HACK: approxmimating cinematic for Rage Pro or Voodoo\n");
		}
	}
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void RoQPrepMcomp( long xoff, long yoff ) 
{
	long i, j, x, y, temp, temp2;

	i=cinTable[currentHandle].samplesPerLine; j=cinTable[currentHandle].samplesPerPixel;
	if ( cinTable[currentHandle].xsize == (cinTable[currentHandle].ysize*4) ) { j = j+j; i = i+i; }
	
	for(y=0;y<16;y++) {
		temp2 = (y+yoff-8)*i;
		for(x=0;x<16;x++) {
			temp = (x+xoff-8)*j;
			decoder().mcomp[(x*16)+y] = cinTable[currentHandle].normalBuffer0-(temp2+temp);
		}
	}
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/

static void initRoQ( void ) 
{
	if (currentHandle < 0) return;

	cinTable[currentHandle].samplesPerPixel = 4;
	ROQ_GenYUVTables();
	RllSetupTable();
}

/******************************************************************************
*
* Function:		
*
* Description:	
*
******************************************************************************/
static bool RoQHeader()
{
    cin_cache& video = cinTable[currentHandle];
    byte header[8];
    if (video.ROQSize < 16 || FS_Read(header, sizeof(header), video.iFile) != sizeof(header)
        || header[0] != 0x84 || header[1] != 0x10) return false;
    video.roqFPS = header[6] | (header[7] << 8);
    if (!video.roqFPS) video.roqFPS = 30;
    video.RoQPlayed = 8;
    video.numQuads = -1;
    video.realTime = Com_Milliseconds();
    video.currTime = 0;
    return true;
}

static unsigned chunkSize(const byte *h)
{
    return h[2] | (h[3] << 8) | (h[4] << 16) | ((unsigned)h[5] << 24);
}

static bool decodeChunk(const byte *header, byte *data, unsigned size, bool packet = false)
{
    cin_cache& video = cinTable[currentHandle];
    cinematics_t& cin = decoder();
    const unsigned id = header[0] | (header[1] << 8);
    const unsigned flags = header[6] | (header[7] << 8);
    switch (id) {
    case ROQ_PACKET:
        if (packet) return false;
        for (unsigned i = 0; i < flags; ++i) {
            if (size < 8) return false;
            unsigned length = chunkSize(data);
            if (length > size - 8 || !decodeChunk(data, data + 8, length, true)) return false;
            data += 8 + length;
            size -= 8 + length;
        }
        return size == 0;
    case ROQ_QUAD_INFO: {
        if (size < 8) return false;
        unsigned w = data[0] | (data[1] << 8), h = data[2] | (data[3] << 8);
        if (!w || !h || (w % 8) || (h % 8) ||
            w > sizeof(cin.linbuf) / 8 / h || (w / 8) * (h / 8) * 5 >= sizeof(cin.qStatus[0]) / sizeof(cin.qStatus[0][0]))
            return false;
        readQuadInfo(data);
        setupQuad(0, 0);
        if (video.numQuads < 0) video.numQuads = 0;
        return true;
    }
    case ROQ_CODEBOOK:
        return decodeCodeBook(data, size, flags);
    case ROQ_QUAD_VQ: {
        if (video.numQuads < 0) return false;
        unsigned page = video.numQuads & 1;
        video.normalBuffer0 = video.t[page];
        RoQPrepMcomp((signed char)header[7], (signed char)header[6]);
        if (!blitVQQuad32fs(cin.qStatus[page], data, data + size)) return false;
        video.buf = cin.linbuf + page * video.screenDelta;
        if (!video.numQuads) memcpy(cin.linbuf + video.screenDelta, cin.linbuf, video.screenDelta);
        ++video.numQuads;
        video.dirty = qtrue;
        return true;
    }
    case ZA_SOUND_MONO:
    case ZA_SOUND_STEREO: {
        if (video.silent || (video.sidecar && S_MovieAudioActive())) return true;
        const int channels = id == ZA_SOUND_MONO ? 1 : 2;
        const unsigned frames = size / channels;
        if (size % channels || frames > sizeof(cin.pcm) / sizeof(cin.pcm[0]) / 2) return false;
        decodeAudio(data, frames, channels, flags);
        return true;
    }
    case ROQ_QUAD_HANG:
    case ROQ_QUAD_JPEG:
        return true;
    default:
        return false;
    }
}

static void RoQInterrupt()
{
    cin_cache& video = cinTable[currentHandle];
    if (video.RoQPlayed == video.ROQSize) {
        if (video.holdAtEnd && video.buf) video.status = FMV_IDLE;
        else if (video.looping && video.buf && FS_Seek(video.iFile, 0, FS_SEEK_SET) >= 0 && RoQHeader()) {
            memset(video.decoder, 0, sizeof(*video.decoder));
            video.buf = nullptr;
            initRoQ();
            if (video.sidecar) video.sidecar = S_SetupMovieAudio(video.fileName);
            video.status = FMV_LOOPED;
        } else video.status = FMV_EOF;
        return;
    }
    byte header[8];
    if (video.ROQSize - video.RoQPlayed < 8 || FS_Read(header, 8, video.iFile) != 8) {
        video.status = FMV_EOF;
        return;
    }
    const unsigned size = chunkSize(header);
    if (size > sizeof(decoder().file) || size > video.ROQSize - video.RoQPlayed - 8 ||
        FS_Read(decoder().file, size, video.iFile) != size ||
        !decodeChunk(header, decoder().file, size)) {
        video.status = FMV_EOF;
        return;
    }
    video.RoQPlayed += size + 8;
}

static void RoQShutdown( void ) {
    const char *s;
    cin_cache& video = cinTable[currentHandle];
    const bool system = video.alterGameState;
    if (video.sidecar) S_StopMovieAudio();
    S_StopMoviePCM(currentHandle);
    delete video.decoder;
    video.decoder = nullptr;
    video.buf = nullptr;
    Com_DPrintf("finished cinematic\n");
	cinTable[currentHandle].status = FMV_IDLE;

	if (cinTable[currentHandle].iFile) {
		FS_FCloseFile( cinTable[currentHandle].iFile );
		cinTable[currentHandle].iFile = 0;
	}


	if (cinTable[currentHandle].alterGameState) {
		clc.state = video.previousState;
		// we can't just do a vstr nextmap, because
		// if we are aborting the intro cinematic with
		// a devmap command, nextmap would be valid by
		// the time it was referenced
		s = Cvar_VariableString( "nextmap" );
		if ( s[0] ) {
			Cbuf_ExecuteText( EXEC_APPEND, va("%s\n", s) );
			Cvar_Set( "nextmap", "" );
		}
		CL_handle = -1;
	}

	cinTable[currentHandle].fileName[0] = 0;
	currentHandle = -1;

	if (system) CL_FinishedCinematic();
}

static void CL_FinishedCinematic()
{
	const  char* s;

	if (!CL_FinishedIntro())
	{
		CL_FinishedStartStage();
		return;
	}

    s = Cvar_VariableString("nextmap");
    if (*s)
    {
        Cbuf_ExecuteText(EXEC_APPEND, va("%s\n", s));
        Cvar_Set("nextmap", "");
    }
}

/*
==================
CIN_StopCinematic
==================
*/
e_status CIN_StopCinematic(int handle) {
	
	if (handle < 0 || handle >= MAX_VIDEO_HANDLES || !cinTable[handle].decoder) return FMV_EOF;
    currentHandle = handle;
    cinTable[currentHandle].status = FMV_EOF;
	RoQShutdown();

	return FMV_EOF;
}

/*
==================
CIN_RunCinematic

Fetch and decompress the pending frame
==================
*/


e_status CIN_RunCinematic (int handle)
{
    if (handle < 0 || handle >= MAX_VIDEO_HANDLES || !cinTable[handle].decoder) return FMV_EOF;
    currentHandle = handle;
    cin_cache& video = cinTable[handle];
    if (video.playonwalls < -1 || (video.alterGameState && clc.state != CA_CINEMATIC)
        || video.status == FMV_IDLE) return video.status;

    int now = Com_Milliseconds();
    long delta = std::clamp<long>((int)((unsigned)now - (unsigned)video.realTime), 0, 100);
    video.realTime = now;
    int64_t next = video.currTime + delta;
    if (video.sidecar) {
        long pos = S_CurrentMoviePosition();
        if (pos > video.currTime)
            next += delta * (pos - next) / 100;
    }
    video.currTime = std::clamp(next, video.currTime, video.currTime + 100);
    int64_t target = 1 + (int64_t)video.currTime * video.roqFPS / 1000;
    // Bound both work and wall time when several handles resume after a stall.
    for (int chunks = 0; chunks < 128 && video.numQuads < target && video.status == FMV_PLAY; ++chunks) {
        RoQInterrupt();
        if ((unsigned)Com_Milliseconds() - (unsigned)now >= 16) break;
    }
    if (video.status == FMV_LOOPED) video.status = FMV_PLAY;
    e_status status = video.status;
    if (status == FMV_EOF) RoQShutdown();
    return status;
}

/*
==================
CIN_PlayCinematic
==================
*/
int CIN_PlayCinematic( const char *arg, int x, int y, int w, int h, int systemBits ) {
	char	name[MAX_OSPATH];
	int		i;

	if (strstr(arg, "/") == NULL && strstr(arg, "\\") == NULL) {
		Com_sprintf (name, sizeof(name), "video/%s", arg);
	} else {
		Com_sprintf (name, sizeof(name), "%s", arg);
	}

	if (!(systemBits & CIN_system)) {
		for ( i = 0 ; i < MAX_VIDEO_HANDLES ; i++ ) {
			if (!strcmp(cinTable[i].fileName, name) ) {
				return i;
			}
		}
	}

	Com_DPrintf("CIN_PlayCinematic( %s )\n", arg);

	currentHandle = CIN_HandleForVideo();

	cinTable[currentHandle] = {};

	Q_strncpyz(cinTable[currentHandle].fileName, name, sizeof(cinTable[currentHandle].fileName));

	cinTable[currentHandle].ROQSize = 0;
	cinTable[currentHandle].ROQSize = FS_FOpenFileRead (cinTable[currentHandle].fileName, &cinTable[currentHandle].iFile, qtrue, qtrue);

	if (cinTable[currentHandle].ROQSize<=0) {
		if (cinTable[currentHandle].iFile) FS_FCloseFile(cinTable[currentHandle].iFile);
		cinTable[currentHandle] = {};
		Com_DPrintf("play(%s), ROQSize<=0\n", arg);
		return -1;
	}

	CIN_SetExtents(currentHandle, x, y, w, h);
	CIN_SetLooping(currentHandle, (systemBits & CIN_loop)!=0);

	cinTable[currentHandle].CIN_HEIGHT = DEFAULT_CIN_HEIGHT;
	cinTable[currentHandle].CIN_WIDTH  =  DEFAULT_CIN_WIDTH;
	cinTable[currentHandle].holdAtEnd = (systemBits & CIN_hold) != 0;
	cinTable[currentHandle].alterGameState = (systemBits & CIN_system) != 0;
	cinTable[currentHandle].playonwalls = 1;
	cinTable[currentHandle].silent = (systemBits & CIN_silent) != 0;
	cinTable[currentHandle].shader = (systemBits & CIN_shader) != 0;

	if (cinTable[currentHandle].alterGameState) {
		// close the menu
		//uie.SetActiveMenu( UIMENU_NONE );
	} else {
		cinTable[currentHandle].playonwalls = cl_inGameVideo->integer;
	}

	cinTable[currentHandle].previousState = clc.state;
    if (RoQHeader()) {
        cinTable[currentHandle].decoder = new cinematics_t{};
        initRoQ();

		cinTable[currentHandle].status = FMV_PLAY;
		Com_DPrintf("trFMV::play(), playing %s\n", arg);

		if (cinTable[currentHandle].alterGameState) {
			clc.state = CA_CINEMATIC;
		}

		return currentHandle;
	}
	Com_DPrintf("trFMV::play(), invalid RoQ ID\n");

	FS_FCloseFile(cinTable[currentHandle].iFile);
    cinTable[currentHandle] = {};
    currentHandle = -1;
    return -1;
}

void CIN_SetExtents (int handle, int x, int y, int w, int h) {
	if (handle < 0 || handle>= MAX_VIDEO_HANDLES || cinTable[handle].status == FMV_EOF) return;
	cinTable[handle].xpos = x;
	cinTable[handle].ypos = y;
	cinTable[handle].width = w;
	cinTable[handle].height = h;
	cinTable[handle].dirty = qtrue;
}

void CIN_SetLooping(int handle, qboolean loop) {
	if (handle < 0 || handle>= MAX_VIDEO_HANDLES || cinTable[handle].status == FMV_EOF) return;
	cinTable[handle].looping = loop;
}

/*
==================
CIN_ResampleCinematic

Resample cinematic to 256x256 and store in buf2
==================
*/
void CIN_ResampleCinematic(int handle, int *buf2) {
	int ix, iy;
    int *buf3 = (int *)cinTable[handle].buf;
    if (cinTable[handle].CIN_WIDTH == 512 && cinTable[handle].CIN_HEIGHT == 512) {
		byte *bc2, *bc3;
		int	ic, iiy;

		bc2 = (byte *)buf2;
		bc3 = (byte *)buf3;
		for (iy = 0; iy<256; iy++) {
			iiy = iy<<12;
			for (ix = 0; ix<2048; ix+=8) {
				for(ic = ix;ic<(ix+4);ic++) {
					*bc2=(bc3[iiy+ic]+bc3[iiy+4+ic]+bc3[iiy+2048+ic]+bc3[iiy+2048+4+ic])>>2;
					bc2++;
				}
			}
		}
	} else if (cinTable[handle].CIN_WIDTH == 512 && cinTable[handle].CIN_HEIGHT == 256) {
		byte *bc2, *bc3;
		int	ic, iiy;

		bc2 = (byte *)buf2;
		bc3 = (byte *)buf3;
		for (iy = 0; iy<256; iy++) {
			iiy = iy<<11;
			for (ix = 0; ix<2048; ix+=8) {
				for(ic = ix;ic<(ix+4);ic++) {
					*bc2=(bc3[iiy+ic]+bc3[iiy+4+ic])>>1;
					bc2++;
				}
			}
		}
	} else {
		for (iy = 0; iy<256; iy++) {
			for (ix = 0; ix<256; ix++) {
					buf2[(iy<<8)+ix] = buf3[(iy * cinTable[handle].CIN_HEIGHT / 256) * cinTable[handle].CIN_WIDTH + ix * cinTable[handle].CIN_WIDTH / 256];
			}
		}
	}
}

/*
==================
CIN_DrawCinematic
==================
*/
void CIN_DrawCinematic (int handle) {
	float	x, y, w, h;
	byte	*buf;

	if (handle < 0 || handle>= MAX_VIDEO_HANDLES || cinTable[handle].status == FMV_EOF) return;

	if (!cinTable[handle].buf) {
		return;
	}

	x = cinTable[handle].xpos;
	y = cinTable[handle].ypos;
	w = cinTable[handle].width;
	h = cinTable[handle].height;
	buf = cinTable[handle].buf;
	SCR_AdjustFrom640( &x, &y, &w, &h );

	if (cinTable[handle].dirty && (cinTable[handle].CIN_WIDTH != cinTable[handle].drawX || cinTable[handle].CIN_HEIGHT != cinTable[handle].drawY)) {
		int *buf2;

		buf2 = ( int * )Hunk_AllocateTempMemory( 256*256*4 );

		CIN_ResampleCinematic(handle, buf2);

		re.DrawStretchRaw( x, y, w, h, 256, 256, 0, (byte *)buf2);
		cinTable[handle].dirty = qfalse;
		Hunk_FreeTempMemory(buf2);
		return;
	}

	re.DrawStretchRaw( x, y, w, h, cinTable[handle].drawX, cinTable[handle].drawY, 0, buf);
	cinTable[handle].dirty = qfalse;
}

static void CL_PlayRoQ(const char* name, const char* arg, const char* option)
{
    int flags = CIN_system;
    if ((option && *option == '1') || !Q_stricmp(arg, "demoend.roq") || !Q_stricmp(arg, "end.roq"))
        flags |= CIN_hold;
    const int handle = CIN_PlayCinematic(name, 0, 0, 640, 480, flags);
    if (handle < 0) {
        CL_FinishedCinematic();
        return;
    }
    CL_handle = handle;
    if (cl_movieaudio->integer) cinTable[handle].sidecar = S_SetupMovieAudio(name);
    SCR_RunCinematic();
    UI_CloseConsole();
}

void CL_PlayCinematic_f(void) {
	char	*arg, *s;
	char	name[256];

	if (clc.state == CA_CINEMATIC) {
		SCR_StopCinematic();
	}

	arg = Cmd_Argv( 1 );
	Com_DPrintf("CL_PlayCinematic( %s )\n", arg);
	s = Cmd_Argv(2);

	CL_StartHunkUsers(qfalse);
    S_StopAllSounds2(qtrue);

	Com_sprintf(name, sizeof(name), "video/%s", arg);

	if (Q_stricmp(&name[strlen(name) - 4], ".roq")) {
		Com_Printf("Bad or missing cinematic extension.\n");
		return;
	}

    CL_PlayRoQ(name, arg, s);
}


void SCR_DrawCinematic (void) {
	if (CL_handle >= 0 && CL_handle < MAX_VIDEO_HANDLES) {
		CIN_DrawCinematic(CL_handle);
	}
}

void SCR_RunCinematic (void)
{
	if (CL_handle >= 0 && CL_handle < MAX_VIDEO_HANDLES) {
		CIN_RunCinematic(CL_handle);
	}
}

void SCR_StopCinematic(void) {
	if (CL_handle >= 0 && CL_handle < MAX_VIDEO_HANDLES) {
		CIN_StopCinematic(CL_handle);
	}
}
