#include "../csrc/interface.h"
#include <assert.h>
#include "qcommon/qfiles.h"
#include <stddef.h>
#include <dlfcn.h>
#include "SDL.h"

// A real client stack table is only partially initialized. In particular,
// CM_ClusterPVS must never be read, even during the handshake.
static int refresh_fixture, fixture_dds_reads;
static int reads, releases, input_starts, input_stops;
static const unsigned char picture[] = {
    0,0,2,0,0,0,0,0,0,0,0,0,2,0,1,0,24,32, 0,0,255, 0,255,0
};
// One lightmapped planar face, indexed from one visible leaf.
static long make_world(void **out) {
    struct fixture {
        dheader_t header; dshader_t shader; dplane_t plane; dsurface_t face;
        drawVert_t verts[3]; int indices[3]; int mark; dleaf_t leaf;
        dnode_t node; dmodel_t model; int vis_header[2]; byte pvs;
        byte lightmap[128 * 128 * 3];
    };
    SDL_Delay(5); /* measurable VFS latency inside the front-end callback */
    struct fixture *f=calloc(1,sizeof *f);
    f->header.ident=BSP_IDENT; f->header.version=19;
#define LUMP(slot, member) f->header.lumps[slot]=(lump_t){offsetof(struct fixture,member),sizeof(f->member)}
    LUMP(LUMP_SHADERS,shader); LUMP(LUMP_PLANES,plane); LUMP(LUMP_LIGHTMAPS,lightmap);
    LUMP(LUMP_SURFACES,face); LUMP(LUMP_DRAWVERTS,verts); LUMP(LUMP_DRAWINDEXES,indices);
    LUMP(LUMP_LEAFSURFACES,mark); LUMP(LUMP_LEAFS,leaf); LUMP(LUMP_NODES,node); LUMP(LUMP_MODELS,model);
    LUMP(LUMP_VISIBILITY,vis_header); f->header.lumps[LUMP_VISIBILITY].filelen++;
#undef LUMP
    strcpy(f->shader.shader,"fixture"); f->plane.normal[0]=1;
    f->face.surfaceType=MST_PLANAR; f->face.numVerts=f->face.numIndexes=3;
    f->verts[0].xyz[1]=-4; f->verts[1].xyz[1]=4; f->verts[2].xyz[2]=4;
    for(int i=0;i<3;i++){ f->verts[i].xyz[0]=8; memset(f->verts[i].color,255,4);
        f->indices[i]=i; f->leaf.mins[i]=-32; f->leaf.maxs[i]=32; }
    f->node.children[0]=f->node.children[1]=-1; f->leaf.numLeafSurfaces=1; f->model.numSurfaces=1;
    f->vis_header[0]=f->vis_header[1]=1; f->pvs=0;
    memset(f->lightmap,192,sizeof f->lightmap); *out=f; ++reads; return sizeof *f;
}
static long read_file(const char *path, void **out) {
    if (!out) return !strcmp(path, "fixture.tga") ? (long)sizeof picture : -1L;
    *out = NULL;
    if (!strcmp(path, "fixture.dds")) ++fixture_dds_reads;
    if(!strcmp(path,"fixture.bsp")) return make_world(out);
    if (!strcmp(path, "fixture.tga") || !strcmp(path, "gfx/fonts/fixture.tga")) {
        *out = malloc(sizeof picture);
        memcpy(*out, picture, sizeof picture);
        if (refresh_fixture && !strcmp(path, "fixture.tga")) {
            // The reloaded image has a different width.
            ((unsigned char *)*out)[12] = 1;
        }
        ++reads;
        return sizeof picture;
    }
    if (!strcmp(path, "fonts/fixture.RitualFont")) {
        char *font = malloc(16384);
        int pos = sprintf(font, "RitFont height 12 aspect 1 indirections { ");
        for (int i=0; i<256; i++) pos += sprintf(font+pos, "%d ",i);
        pos += sprintf(font+pos,"} locations { ");
        for (int i=0; i<256; i++) pos += sprintf(font+pos,"{ 0 0 8 12 } ");
        pos += sprintf(font+pos,"}");
        *out = font;
        ++reads;
        return pos;
    }
    return -1;
}
static void release(void *buf) { ++releases; free(buf); }
static void *allocate(int size) { return malloc(size); }
static void print(int level,const char *fmt,...) {
    assert(level==PRINT_ALL && !strcmp(fmt,"%s"));
    va_list args;
    va_start(args,fmt);
    vfprintf(stdout,fmt,args);
    va_end(args);
}
static SDL_Window *window;
static int fullscreen, swap_interval, nograb, input_restarts, compressed_textures;
static cvar_t *setting(const char *name,const char *value,int flags) {
    static cvar_t cvar;
    cvar.integer = 0;
    if (!strcmp(name, "r_mode")) cvar.integer = 3;
    if (!strcmp(name, "r_allowResize")) cvar.integer = 1;
    if (!strcmp(name, "r_swapInterval")) cvar.integer = swap_interval;
    if (!strcmp(name, "r_fullscreen")) cvar.integer = fullscreen;
    if (!strcmp(name, "r_allowExtensions")) cvar.integer = 1;
    if (!strcmp(name, "r_ext_compressed_textures")) cvar.integer = compressed_textures;
    return &cvar;
}
static int is_headless(void) {
    const char *v = getenv("MOHAA_HEADLESS");
    return v && v[0] && strcmp(v, "0") != 0;
}
static void start_input(void *native) {
    window = native;
    if (!is_headless()) assert(window);
    ++input_starts;
}
static void restart_input(void) { ++input_restarts; }
static int read_int(const char *name) { assert(!strcmp(name, "in_nograb")); return nograb; }
static void set_value(const char *name, const char *value) {
    assert(!strcmp(name, "r_fullscreen"));
    fullscreen = atoi(value);
}
static void stop_input(void) { ++input_stops; }
static refexport_t *handshake(GetRefAPI_t get) {
    refimport_t ri;
    ri.Cmd_AddCommand=NULL; ri.Cmd_RemoveCommand=NULL; ri.Cmd_Argc=NULL; ri.Cmd_Argv=NULL;
    ri.FS_FileExists=NULL; ri.FS_WriteFile=NULL;
    ri.CM_BoxTrace=NULL; ri.CG_ProcessInitCommands=NULL; ri.CG_EndTiki=NULL; ri.GetFrameInternal=NULL;
    ri.TIKI_RegisterTikiFlags=NULL; ri.TIKI_CalculateBounds=NULL; ri.TIKI_GlobalRadius=NULL;
    ri.TIKI_GetSkeletor=NULL; ri.TIKI_GetSkel=NULL; ri.TIKI_GetSkelAnimFrame=NULL;
    ri.TIKI_SetPoseInternal=NULL; ri.TIKI_OrientationInternal=NULL; ri.TIKI_IsOnGroundInternal=NULL;
    ri.TIKI_GetNumChannels=NULL; ri.TIKI_GetLocalFromGlobal=NULL; ri.SKEL_GetMorphWeightFrame=NULL;
    ri.Cvar_Set=set_value; ri.Cvar_VariableIntegerValue=read_int; ri.IN_Restart=restart_input;
    ri.Printf=print; ri.Error=NULL; ri.Cvar_Get=setting;
    ri.FS_ReadFile=read_file; ri.FS_ReadFileEx=NULL; ri.FS_FreeFile=release;
    ri.FS_ListFiles=NULL; ri.FS_FreeFileList=NULL;
    ri.Milliseconds=NULL; ri.CL_WriteAVIVideoFrame=NULL;
    ri.Malloc=allocate; ri.Free=free; ri.IN_Init=start_input; ri.IN_Shutdown=stop_input;
    int starts = input_starts;
    refexport_t *api=get(14,&ri);
    assert(api && input_starts == starts + 1);
    assert(api == get(14,&ri) && input_starts == starts + 1);
    // Functions must remain usable after the import storage has been overwritten.
    memset(&ri,0,sizeof ri);
    return api;
}
// UI_ResolutionChange refreshes fonts and shaders before CL_StartHunkUsers.
static void refresh_ui(refexport_t *api) {
    fontheader_t *font = api->LoadFont("fixture");
    assert(font && font->sgl[0] && font->sgl[0]->height == 12);
    assert(api->GetFontStringWidth(font, "AB") == 16);
    assert(api->RegisterShaderNoMip("fixture") > 0);
}
static void metal_frame(refexport_t *api) {
    glconfig_t cfg;
    api->BeginRegistration(&cfg);
    assert(strstr(cfg.renderer_string,"wgpu (") && cfg.vendor_string[0] && (cfg.depthBits == 32 || cfg.depthBits == 24));
    assert(cfg.vidWidth==640 && cfg.vidHeight==480 && cfg.maxTextureSize>=640);
    printf("%s, window %d x %d, texture limit %d\n",cfg.vendor_string,cfg.vidWidth,cfg.vidHeight,cfg.maxTextureSize);
    int shader=api->RegisterShader("fixture");
    assert(shader>0 && api->RegisterShaderNoMip("fixture")==shader);
    assert(api->ImageExists("fixture") && !api->ImageExists("missing"));
    assert(api->GetShaderWidth(shader)==2 && api->GetShaderHeight(shader)==1);
    assert(api->RegisterModel("fixture.spr") > 0 && !api->RegisterModel("missing.spr"));
    int old_reads = reads;
    refresh_fixture=1;
    assert(api->RefreshShaderNoMip("fixture.tga")==shader && reads==old_reads+1);
    assert(api->GetShaderWidth(shader)==1 && api->RegisterShader("fixture")==shader);
    refresh_fixture=0;
    assert(api->RefreshShaderNoMip("fixture")==shader && api->GetShaderWidth(shader)==2);
    fontheader_t *font=api->LoadFont("fixture");
    assert(font && font->sgl[0]->height==12 && api->GetFontStringWidth(font,"AB")==16);
    api->BeginFrame(STEREO_CENTER);
    api->Set2DWindow(0,0,640,480,0,640,480,0,0,1);
    api->Scissor(10,10,620,460);
    api->SetColor(NULL);
    refdef_t rd={0};
    static const byte shared_vis=1;
    api->SetWorldVisData(&shared_vis);
    api->LoadWorld("fixture.bsp");
    assert(api->MapVersion()==19 && api->inPVS(rd.vieworg,rd.vieworg));
    rd.width=640; rd.height=480; rd.fov_x=90; rd.fov_y=74;
    rd.viewaxis[0][0]=rd.viewaxis[1][1]=rd.viewaxis[2][2]=1;
    polyVert_t tri[]={{{8,-2,-1},{0,1},{255,255,255,255}},{{8,2,-1},{1,1},{255,255,255,255}},{{8,0,2},{0.5,0},{255,255,255,255}}};
    api->ClearScene();
    assert(api->AddPolyToScene(shader,3,tri,RF_THIRD_PERSON));
    refEntity_t sprite={0};
    sprite.reType=RT_SPRITE; sprite.entityNumber=17; sprite.radius=2; sprite.origin[0]=10;
    sprite.customShader=shader; memset(sprite.shaderRGBA,255,4);
    api->AddRefEntityToScene(&sprite,ENTITYNUM_NONE);
    assert(api->GetRenderEntity(17)->radius==2);
    api->AddLightToScene(rd.vieworg,16,1,0,0,0);
    api->RenderScene(&rd);
    api->DrawBox(20,20,40,40);
    api->AddBox(21,21,40,40);
    api->DrawStretchPic(60,40,64,64,0,0,1,1,shader);
    api->DrawTilePic(90,90,100,100,shader);
    api->DrawStretchPic2(30,30,50,50,0,0,1,1,0,1,shader);
    api->DrawString(font,"Metal",10,20,-1,NULL);
    byte pixel[4]={255,0,0,255};
    api->DrawStretchRaw(0,0,2,2,1,1,0,pixel);
    pixel[0]=0;
    pixel[1]=255;
    api->DrawStretchRaw(2,0,2,2,1,1,0,pixel);
    int front=-1,back=-1;
    api->EndFrame(&front,&back);
    assert(front>=4 && back>=0);
    printf("Frame CPU timing: %d ms front, %d ms back\n",front,back);
    api->BeginFrame(STEREO_CENTER);
    api->DrawStretchRaw(0,0,2,2,1,1,0,pixel);
    api->EndFrame(NULL,NULL);
    assert(reads==releases);
}
static void window_changes(refexport_t *api) {
    assert(SDL_GetWindowFlags(window) & SDL_WINDOW_RESIZABLE);
    SDL_SetWindowSize(window, 800, 600);
    int w, h;
    SDL_GetWindowSize(window, &w, &h);
    assert(w == 800 && h == 600);
    api->BeginFrame(STEREO_CENTER);
    swap_interval = 1;
    api->EndFrame(NULL, NULL);
    glconfig_t cfg;
    api->BeginRegistration(&cfg);
    assert(cfg.vidWidth == 640 && cfg.vidHeight == 480);

    const char *windowed = getenv("MOHAA_TEST_WINDOWED_ONLY");
    if (windowed && !strcmp(windowed, "1")) return;
    fullscreen = 1;
    api->BeginFrame(STEREO_CENTER);
    api->EndFrame(NULL, NULL);
    assert(SDL_GetWindowFlags(window) & SDL_WINDOW_FULLSCREEN);
    assert(fullscreen && input_restarts == 1);

    fullscreen = 0;
    swap_interval = 0;
    api->BeginFrame(STEREO_CENTER);
    api->EndFrame(NULL, NULL);
    assert(!(SDL_GetWindowFlags(window) & SDL_WINDOW_FULLSCREEN));
    assert(input_restarts == 2);

    fullscreen = nograb = 1;
    api->BeginFrame(STEREO_CENTER);
    api->EndFrame(NULL, NULL);
    assert(!fullscreen && !(SDL_GetWindowFlags(window) & SDL_WINDOW_FULLSCREEN));
}
int main(int argc,char **argv) {
    assert(argc>=2);
    void *module=dlopen(argv[1],RTLD_NOW|RTLD_LOCAL);
    if (!module) { fprintf(stderr,"%s\n",dlerror()); return 1; }
    GetRefAPI_t get=(GetRefAPI_t)dlsym(module,"GetRefAPI");
    assert(get);
    refimport_t ri = {0};
    assert(!get(13,&ri) && !get(15,&ri) && !get(14,NULL));
    if (argc < 3) {
        assert(!SDL_WasInit(SDL_INIT_VIDEO));
        assert(dlclose(module) == 0);
        return 0;
    }
    assert(argc == 3 && !strcmp(argv[2], "--metal"));
    refexport_t *api=handshake(get);
    assert(input_starts == 1 && input_stops == 0);
    assert(!api->ImageExists("fixture") && !api->ImageExists("missing"));
    assert(reads == 0);
    byte *pic=NULL; int width=-1,height=-1;
    assert(api->LoadRawImage("fixture",&pic,&width,&height));
    assert(pic && width==2 && height==1 && pic[0]==255 && pic[3]==255 && pic[5]==255);
    api->FreeRawImage(pic);
    assert(!api->LoadRawImage("missing",&pic,&width,&height));
    assert(!pic && !width && !height && reads==releases);
    vec3_t mins={3,4,5},maxs={6,7,8};
    api->ModelBounds(0,mins,maxs);
    assert(mins[2]==0 && maxs[0]==0);
    orientation_t o=api->TIKI_Orientation(NULL,0);
    assert(o.origin[2]==0 && o.axis[2][2]==1);
    refresh_ui(api);
    assert(fixture_dds_reads == 0);
    api->EndFrame(&width,&height);
    metal_frame(api);
    api->Shutdown(qfalse);
    metal_frame(api);
    if (!is_headless()) window_changes(api);
    assert(input_starts==1 && input_stops==0);
    api->Shutdown(qfalse);
    api->Shutdown(qtrue);
    api->Shutdown(qtrue);
    assert(input_stops==input_starts);
    assert(!SDL_WasInit(SDL_INIT_VIDEO));
    assert(dlclose(module)==0);

    module = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    assert(module);
    get = (GetRefAPI_t)dlsym(module, "GetRefAPI");
    assert(get);
    compressed_textures = 1;
    api = handshake(get);
    assert(input_starts == 2 && input_stops == 1);
    refresh_ui(api);
    assert(fixture_dds_reads > 0);
    metal_frame(api);
    api->Shutdown(qtrue);
    assert(input_stops == input_starts);
    assert(!SDL_WasInit(SDL_INIT_VIDEO));
    assert(dlclose(module) == 0);
    assert(reads == releases);
    return 0;
}
