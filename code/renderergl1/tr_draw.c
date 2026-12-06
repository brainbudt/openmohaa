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
// tr_draw.c -- drawing

#include "tr_local.h"

vec4_t r_colorWhite = { 1.0, 1.0, 1.0, 1.0 };

#define MAX_BATCH_2D_BOXES 256

typedef struct {
	float		x0, y0, x1, y1;
	color4ub_t	rgba;
} box2D_t;

typedef struct {
	box2D_t			boxes[MAX_BATCH_2D_BOXES];
	int				numBoxes;
	unsigned long	stateBits;
} boxBatch2D_t;

static boxBatch2D_t s_boxBatch2D;

static void R_FlushPendingCommandsIfNeeded(void) {
	if (tr.registered && backEndData && backEndData->commands.used > 0) {
		R_IssuePendingRenderCommands();
	}
}

/*
================
RB_Flush2DBoxes
================
*/
void RB_Flush2DBoxes(void) {
	int				i;
	int				numBoxes;
	unsigned long	stateBits;
	byte			lastColor[4];

	if (!s_boxBatch2D.numBoxes) {
		return;
	}

	numBoxes = s_boxBatch2D.numBoxes;
	stateBits = s_boxBatch2D.stateBits;
	s_boxBatch2D.numBoxes = 0;

	GL_DisableMultitexture();
	GL_SetTexture2DEnabled(0, qfalse);
	GL_State(stateBits);

	// Use batched immediate-mode quads rather than switching glVertexPointer format
	// to 2-float client arrays, which thrashes Metal-GL pipeline state when boxes
	// are interleaved with 2D pics and text.
	qglBegin(GL_QUADS);
	for (i = 0; i < numBoxes; i++) {
		const box2D_t *box = &s_boxBatch2D.boxes[i];
		if (i == 0 ||
			box->rgba[0] != lastColor[0] || box->rgba[1] != lastColor[1] ||
			box->rgba[2] != lastColor[2] || box->rgba[3] != lastColor[3]) {
			qglColor4ubv(box->rgba);
			lastColor[0] = box->rgba[0];
			lastColor[1] = box->rgba[1];
			lastColor[2] = box->rgba[2];
			lastColor[3] = box->rgba[3];
		}
		qglVertex2f(box->x0, box->y0);
		qglVertex2f(box->x1, box->y0);
		qglVertex2f(box->x1, box->y1);
		qglVertex2f(box->x0, box->y1);
	}
	qglEnd();

	glState.colorIsWhite = (lastColor[0] == 255 && lastColor[1] == 255 &&
		lastColor[2] == 255 && lastColor[3] == 255);
	GL_SetTexture2DEnabled(0, qtrue);
}

static void R_Queue2DBox(float x, float y, float w, float h, unsigned long stateBits) {
	box2D_t *box;

	R_FlushPendingCommandsIfNeeded();

	if (s_boxBatch2D.numBoxes > 0 &&
		(s_boxBatch2D.stateBits != stateBits || s_boxBatch2D.numBoxes >= MAX_BATCH_2D_BOXES)) {
		RB_Flush2DBoxes();
	}

	if (!s_boxBatch2D.numBoxes) {
		s_boxBatch2D.stateBits = stateBits;
	}

	box = &s_boxBatch2D.boxes[s_boxBatch2D.numBoxes++];
	box->x0 = x;
	box->y0 = y;
	box->x1 = x + w;
	box->y1 = y + h;
	box->rgba[0] = backEnd.color2D[0];
	box->rgba[1] = backEnd.color2D[1];
	box->rgba[2] = backEnd.color2D[2];
	box->rgba[3] = backEnd.color2D[3];

	if (!tr.registered || (r_skipBackEnd && r_skipBackEnd->integer)) {
		RB_Flush2DBoxes();
	}
}

static ID_INLINE void R_Draw2DQuad(shader_t *shader, float x0, float y0, float x1, float y1,
	float s1, float t1, float s2, float t2)
{
	color4ub_t vcol;
	unsigned int packedCol;

	vcol[0] = (byte)((float)backEnd.color2D[0] * tr.identityLightByte);
	vcol[1] = (byte)((float)backEnd.color2D[1] * tr.identityLightByte);
	vcol[2] = (byte)((float)backEnd.color2D[2] * tr.identityLightByte);
	vcol[3] = (byte)((float)backEnd.color2D[3] * 255.0f);
	Com_Memcpy(&packedCol, vcol, sizeof(packedCol));

	RB_BeginSurface(shader);

	tess.xyz[0][0] = x0; tess.xyz[0][1] = y0; tess.xyz[0][2] = 0.0f;
	tess.xyz[1][0] = x1; tess.xyz[1][1] = y0; tess.xyz[1][2] = 0.0f;
	tess.xyz[2][0] = x0; tess.xyz[2][1] = y1; tess.xyz[2][2] = 0.0f;
	tess.xyz[3][0] = x1; tess.xyz[3][1] = y1; tess.xyz[3][2] = 0.0f;

	tess.texCoords[0][0][0] = s1; tess.texCoords[0][0][1] = t1;
	tess.texCoords[1][0][0] = s2; tess.texCoords[1][0][1] = t1;
	tess.texCoords[2][0][0] = s1; tess.texCoords[2][0][1] = t2;
	tess.texCoords[3][0][0] = s2; tess.texCoords[3][0][1] = t2;

	Com_Memcpy(tess.vertexColors[0], &packedCol, sizeof(packedCol));
	Com_Memcpy(tess.vertexColors[1], &packedCol, sizeof(packedCol));
	Com_Memcpy(tess.vertexColors[2], &packedCol, sizeof(packedCol));
	Com_Memcpy(tess.vertexColors[3], &packedCol, sizeof(packedCol));

	tess.indexes[0] = 0;
	tess.indexes[1] = 1;
	tess.indexes[2] = 2;
	tess.indexes[3] = 2;
	tess.indexes[4] = 1;
	tess.indexes[5] = 3;

	tess.vertexColorValid = qtrue;
	tess.numVertexes = 4;
	tess.numIndexes = 6;

	RB_EndSurface();
}

/*
================
Draw_SetColor
================
*/
void Draw_SetColor(const vec4_t rgba) {
#if 1
	if (!rgba) {
		rgba = r_colorWhite;
	}

	backEnd.color2D[0] = (byte)(rgba[0] * tr.identityLightByte);
	backEnd.color2D[1] = (byte)(rgba[1] * tr.identityLightByte);
	backEnd.color2D[2] = (byte)(rgba[2] * tr.identityLightByte);
	backEnd.color2D[3] = (byte)(rgba[3] * 255.0);
#else
	RE_SetColor(rgba);
#endif
}

/*
================
Draw_StretchPic
================
*/
void Draw_StretchPic(float x, float y, float w, float h, float s1, float t1, float s2, float t2, qhandle_t hShader) {
#if 1
	shader_t* shader;

	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();

	if (hShader) {
		shader = R_GetShaderByHandle(hShader);
	}
	else {
		shader = tr.defaultShader;
	}

	if (w <= 0) {
		w = shader->unfoggedStages[0]->bundle[0].image[0]->width;
		h = shader->unfoggedStages[0]->bundle[0].image[0]->height;
	}

	R_Draw2DQuad(shader, x, y, x + w, y + h, s1, t1, s2, t2);
#else
	RE_StretchPic(x, y, w, h, s1, t1, s2, t2, hShader);
#endif
}

/*
================
Draw_StretchPic2
================
*/
void Draw_StretchPic2(float x, float y, float w, float h, float s1, float t1, float s2, float t2, float sx, float sy, qhandle_t hShader) {
	shader_t* shader;
	float halfWidth, halfHeight;
	float scaledWidth1, scaledHeight1;
	float scaledWidth2, scaledHeight2;

	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();

	if (hShader) {
		shader = R_GetShaderByHandle(hShader);
	}
	else {
		shader = tr.defaultShader;
	}

	if (w <= 0) {
		w = shader->unfoggedStages[0]->bundle[0].image[0]->width;
		h = shader->unfoggedStages[0]->bundle[0].image[0]->height;
	}

	halfWidth = w * 0.5f;
	halfHeight = h * 0.5f;
	scaledWidth1 = halfWidth * sy;
	scaledHeight1 = halfHeight * sx;
	scaledWidth2 = halfWidth * sx;
	scaledHeight2 = halfHeight * sy;

	// draw the pic
	RB_Color4f(backEnd.color2D[0], backEnd.color2D[1], backEnd.color2D[2], backEnd.color2D[3]);
	RB_BeginSurface(shader);

	RB_Texcoord2f(s1, t1);
	RB_Vertex3f(x + halfWidth - (scaledWidth2 + -scaledHeight2), y + halfWidth - scaledHeight1 - scaledWidth1, 0);

	RB_Texcoord2f(t2, t1);
	RB_Vertex3f(scaledWidth2 - -scaledHeight2 + x + halfWidth, scaledWidth1 - scaledHeight1 + y + halfWidth, 0);

	RB_Texcoord2f(s1, s2);
	RB_Vertex3f(x+ halfWidth - (scaledWidth2 + scaledHeight2), scaledHeight1 - scaledWidth1 + y + halfWidth, 0);

	RB_Texcoord2f(t2, s2);
	RB_Vertex3f(scaledWidth2 - scaledHeight2 + x + halfWidth, scaledWidth1 + scaledHeight1 + y + halfWidth, 0);

	RB_StreamEnd();
}


/*
================
Draw_TilePic
================
*/
void Draw_TilePic(float x, float y, float w, float h, qhandle_t hShader) {
	shader_t* shader;
	float		picw, pich;

	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();

	if (hShader) {
		shader = R_GetShaderByHandle(hShader);
	}
	else {
		shader = tr.defaultShader;
	}

	if (w <= 0) {
		w = shader->unfoggedStages[0]->bundle[0].image[0]->width;
		h = shader->unfoggedStages[0]->bundle[0].image[0]->height;
	}

	picw = shader->unfoggedStages[0]->bundle[0].image[0]->uploadWidth;
	pich = shader->unfoggedStages[0]->bundle[0].image[0]->uploadHeight;

	R_Draw2DQuad(shader, x, y, x + w, y + h, x / picw, y / pich, (x + w) / picw, (y + h) / pich);
}

/*
================
Draw_TilePicOffset
================
*/
void Draw_TilePicOffset(float x, float y, float w, float h, qhandle_t hShader, int offsetX, int offsetY) {
	shader_t* shader;
	float		picw, pich;

	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();

	if (hShader) {
		shader = R_GetShaderByHandle(hShader);
	}
	else {
		shader = tr.defaultShader;
	}

	if (w <= 0) {
		w = shader->unfoggedStages[0]->bundle[0].image[0]->width;
		h = shader->unfoggedStages[0]->bundle[0].image[0]->height;
	}

	picw = shader->unfoggedStages[0]->bundle[0].image[0]->uploadWidth;
	pich = shader->unfoggedStages[0]->bundle[0].image[0]->uploadHeight;

	R_Draw2DQuad(shader, x + offsetX, y + offsetY, x + offsetX + w, y + offsetY + h,
		x / picw, y / pich, (x + w) / picw, (y + h) / pich);
}

/*
================
Draw_TrianglePic
================
*/
void Draw_TrianglePic(const vec2_t vPoints[3], const vec2_t vTexCoords[3], qhandle_t hShader) {
	int			i;
	shader_t* shader;

	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();

	if (hShader) {
		shader = R_GetShaderByHandle(hShader);
	}
	else {
		shader = tr.defaultShader;
	}

	// draw the pic
	RB_Color4f(backEnd.color2D[0], backEnd.color2D[1], backEnd.color2D[2], backEnd.color2D[3]);

	RB_BeginSurface(shader);

	for (i = 0; i < 3; i++) {
		RB_Texcoord2f(vTexCoords[i][0], vTexCoords[i][1]);
		RB_Vertex2f(vPoints[i][0], vPoints[i][1]);
	}

	RB_StreamEnd();
}

/*
================
RE_DrawBackground_TexSubImage
================
*/
void RE_DrawBackground_TexSubImage(int cols, int rows, int bgr, byte* data) {
	GLenum	format;
	int		w, h;

	w = glConfig.vidWidth;
	h = glConfig.vidHeight;

	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();
	qglFinish();

	if (bgr) {
		format = GL_BGR_EXT;
	}
	else {
		format = GL_RGB;
	}

	GL_DisableMultitexture();
	GL_BindUnit(0, tr.scratchImage);

	if (cols == tr.scratchImage->width && rows == tr.scratchImage->height && format == tr.scratchImage->internalFormat)
	{
		qglTexSubImage2D(3553, 0, 0, 0, cols, rows, format, 5121, data);
	}
	else
	{
		tr.scratchImage->uploadWidth = cols;
		tr.scratchImage->uploadHeight = rows;
		tr.scratchImage->internalFormat = format;
		qglTexImage2D(GL_TEXTURE_2D, 0, 3, cols, rows, 0, format, 5121, data);
		qglTexParameterf(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, 9729.0);
		qglTexParameterf(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, 9729.0);
	}

	GL_Cull(CT_TWO_SIDED);
	GL_State(GLS_DEPTHTEST_DISABLE);
	GL_SetTexture2DEnabled(0, qtrue);
	qglColor4ubv(backEnd.color2D);
	glState.colorIsWhite = qfalse;

	qglBegin(GL_QUADS);

	qglTexCoord2f(0.5 / (GLfloat)cols, ((GLfloat)rows - 0.5) / rows);
	qglVertex2f(0, 0);

	qglTexCoord2f(((GLfloat)cols - 0.5) / cols, ((GLfloat)rows - 0.5) / rows);
	qglVertex2f(w, 0);

	qglTexCoord2f(((GLfloat)cols - 0.5) / cols, 0.5 / (GLfloat)rows);
	qglVertex2f(w, h);

	qglTexCoord2f(0.5 / (GLfloat)rows, 0.5 / (GLfloat)rows);
	qglVertex2f(0, h);

	qglEnd();
}

/*
================
RE_DrawBackground_DrawPixels
================
*/
void RE_DrawBackground_DrawPixels(int cols, int rows, int bgr, byte* data) {
	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();

	GL_DisableMultitexture();
	GL_State(0);
	GL_SetTexture2DEnabled(0, qfalse);

	qglPixelZoom(glConfig.vidWidth / rows, glConfig.vidHeight / cols);

	if (bgr) {
		qglDrawPixels(cols, rows, GL_BGR, GL_UNSIGNED_BYTE, data);
	} else {
		qglDrawPixels(cols, rows, GL_RGB, GL_UNSIGNED_BYTE, data);
	}

	qglPixelZoom(1.0, 1.0);

	GL_SetTexture2DEnabled(0, qtrue);
}

/*
================
AddBox
================
*/
void AddBox(float x, float y, float w, float h) {
	R_Queue2DBox(x, y, w, h, GLS_DEPTHTEST_DISABLE | GLS_SRCBLEND_ONE | GLS_DSTBLEND_ONE);
}

/*
================
DrawBox
================
*/
void DrawBox(float x, float y, float w, float h) {
	R_Queue2DBox(x, y, w, h, GLS_DEPTHTEST_DISABLE | GLS_DSTBLEND_ONE_MINUS_SRC_ALPHA | GLS_SRCBLEND_SRC_ALPHA);
}

/*
================
DrawLineLoop
================
*/
void DrawLineLoop(const vec2_t* points, int count, int stipple_factor, int stipple_mask) {
	int		i;

	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();

	GL_DisableMultitexture();
	GL_SetTexture2DEnabled(0, qfalse);
	qglColor4ubv(backEnd.color2D);
	glState.colorIsWhite = qfalse;

	if (stipple_factor) {
		qglEnable(GL_LINE_STIPPLE);
		qglLineStipple(stipple_factor, stipple_mask);
	}

	qglBegin(GL_LINE_LOOP);

	for (i = 0; i < count; i++) {
		qglVertex2f(points[i][0], points[i][1]);
	}

	qglEnd();

	GL_SetTexture2DEnabled(0, qtrue);

	if (stipple_factor) {
		qglDisable(GL_LINE_STIPPLE);
	}
}

/*
================
Set2DWindow
================
*/
void Set2DWindow(int x, int y, int w, int h, float left, float right, float bottom, float top, float n, float f) {
	RB_Flush2DBoxes();
	R_FlushPendingCommandsIfNeeded();
	GL_DisableMultitexture();
	qglViewport(x, y, w, h);
	qglScissor(x, y, w, h);
	qglMatrixMode(GL_PROJECTION);
	qglLoadIdentity();
	qglOrtho(left, right, bottom, top, n, f);
	qglMatrixMode(GL_MODELVIEW);

	qglLoadIdentity();
	GL_State(GLS_DEPTHTEST_DISABLE | GLS_DSTBLEND_ONE_MINUS_SRC_ALPHA | GLS_SRCBLEND_SRC_ALPHA);
	GL_Cull(CT_TWO_SIDED);
	qglDisable(GL_CLIP_PLANE0);
	// Make sure to disable the fog to avoid messing up with the UI
	qglDisable(GL_FOG);
	qglFogf(GL_FOG_START, 0);

	if (r_reset_tc_array->integer) {
		GL_SetTexCoordArrayEnabled(0, qfalse);
	}

	if (!backEnd.in2D)
	{
		backEnd.refdef.time = ri.Milliseconds();
		backEnd.in2D = qtrue;
		backEnd.refdef.floatTime = backEnd.refdef.time / 1000.0;
        backEnd.shaderStartTime = 0; 
	}
}

/*
================
RE_Scissor
================
*/
void RE_Scissor(int x, int y, int width, int height) {
	RB_Flush2DBoxes();
	qglEnable(GL_SCISSOR_TEST);
	qglScissor(x, y, width, height);
}

/*
================
Set2DInitialShaderTime
================
*/
void Set2DInitialShaderTime(float startTime)
{
	if (backEnd.in2D)
	{
		backEnd.shaderStartTime = startTime;
	}
}
