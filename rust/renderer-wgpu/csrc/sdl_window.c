#include <stdint.h>
#include "SDL.h"
#if defined(__APPLE__)
#include "SDL_metal.h"
#define WINDOW_BACKEND SDL_WINDOW_METAL
#elif defined(_WIN32)
#include "SDL_syswm.h"
#define WINDOW_BACKEND 0
#else
#include "SDL_syswm.h"
#include "SDL_vulkan.h"
#define WINDOW_BACKEND SDL_WINDOW_VULKAN
#endif

static int env_enabled(const char *name) {
    const char *v = SDL_getenv(name);
    return v != NULL && v[0] != '\0' && SDL_strcmp(v, "0") != 0;
}

static void apply_headless_hints(int headless) {
    if (!headless) return;
#if defined(__APPLE__)
#ifdef SDL_HINT_MAC_BACKGROUND_APP
    SDL_SetHint(SDL_HINT_MAC_BACKGROUND_APP, "1");
#else
    SDL_SetHint("SDL_MAC_BACKGROUND_APP", "1");
#endif
#endif
#ifdef SDL_HINT_WINDOW_NO_ACTIVATION_WHEN_SHOWN
    SDL_SetHint(SDL_HINT_WINDOW_NO_ACTIVATION_WHEN_SHOWN, "1");
#else
    SDL_SetHint("SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN", "1");
#endif
}

int renderer_video_init(void) {
    int headless = env_enabled("MOHAA_HEADLESS");
#if defined(__APPLE__)
    SDL_SetHint(SDL_HINT_VIDEO_MAC_FULLSCREEN_SPACES, "0");
#endif
    apply_headless_hints(headless);
    return SDL_InitSubSystem(SDL_INIT_VIDEO);
}
void renderer_video_quit(void) { SDL_QuitSubSystem(SDL_INIT_VIDEO); }
SDL_Window *renderer_window(int w, int h, int fullscreen, int resizable) {
    int headless = env_enabled("MOHAA_HEADLESS");
    if (w == 0 && h == 0) {
        SDL_DisplayMode mode;
        if (SDL_GetDesktopDisplayMode(0, &mode) == 0) { w = mode.w; h = mode.h; }
        else { w = 640; h = 480; }
    }
#if defined(__APPLE__)
    SDL_SetHint(SDL_HINT_VIDEO_MAC_FULLSCREEN_SPACES, "0");
#endif
    apply_headless_hints(headless);
    Uint32 flags = WINDOW_BACKEND | SDL_WINDOW_ALLOW_HIGHDPI |
        (resizable ? SDL_WINDOW_RESIZABLE : 0) |
        (fullscreen ? SDL_WINDOW_FULLSCREEN_DESKTOP : 0);
    if (headless) {
        flags |= SDL_WINDOW_HIDDEN;
        flags &= ~((Uint32)SDL_WINDOW_FULLSCREEN_DESKTOP);
    }
    return SDL_CreateWindow("OpenMoHAA", SDL_WINDOWPOS_CENTERED, SDL_WINDOWPOS_CENTERED,
        w, h, flags);
}
int renderer_fullscreen(SDL_Window *window) {
    return !!(SDL_GetWindowFlags(window) & SDL_WINDOW_FULLSCREEN);
}
int renderer_set_fullscreen(SDL_Window *window, int fullscreen) {
    return SDL_SetWindowFullscreen(window, fullscreen ? SDL_WINDOW_FULLSCREEN_DESKTOP : 0);
}
#if defined(__APPLE__)
SDL_MetalView metal_view(SDL_Window *w) { return SDL_Metal_CreateView(w); }
void *metal_layer(SDL_MetalView v) { return SDL_Metal_GetLayer(v); }
void metal_drop_view(SDL_MetalView v) { SDL_Metal_DestroyView(v); }
#else
// 1 = Win32, 2 = Xlib, 3 = Wayland. All handles are borrowed from SDL.
int native_handles(SDL_Window *w, void **display, uintptr_t *window, int *screen) {
    SDL_SysWMinfo info;
    *screen = 0;
    SDL_VERSION(&info.version);
    if (!SDL_GetWindowWMInfo(w, &info)) return 0;
    switch (info.subsystem) {
#ifdef SDL_VIDEO_DRIVER_WINDOWS
    case SDL_SYSWM_WINDOWS:
        *window = (uintptr_t)info.info.win.window;
        *display = info.info.win.hinstance;
        return 1;
#endif
#ifdef SDL_VIDEO_DRIVER_X11
    case SDL_SYSWM_X11:
        *display = info.info.x11.display;
        *screen = DefaultScreen(info.info.x11.display);
        *window = info.info.x11.window;
        return 2;
#endif
#ifdef SDL_VIDEO_DRIVER_WAYLAND
    case SDL_SYSWM_WAYLAND:
        *display = info.info.wl.display;
        *window = (uintptr_t)info.info.wl.surface;
        return 3;
#endif
    default: return 0;
    }
}
#endif
void renderer_sizes(SDL_Window *w, int *lw, int *lh, int *dw, int *dh) {
    SDL_GetWindowSize(w, lw, lh);
#ifdef __APPLE__
    SDL_Metal_GetDrawableSize(w, dw, dh);
#elif defined(_WIN32)
#if SDL_VERSION_ATLEAST(2, 26, 0)
    SDL_GetWindowSizeInPixels(w, dw, dh);
#else
    *dw = *lw; *dh = *lh;
#endif
#else
    SDL_Vulkan_GetDrawableSize(w, dw, dh);
#endif
}
void renderer_drop_window(SDL_Window *w) { SDL_DestroyWindow(w); }
const char *renderer_error(void) { return SDL_GetError(); }
void renderer_print(void (*print)(int, const char *, ...), const char *msg) {
    if (print) print(0, "%s", msg); /* PRINT_ALL */
}
