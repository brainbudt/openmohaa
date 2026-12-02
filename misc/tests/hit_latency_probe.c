// Shared by the temporary engine, game and cgame binaries. Frame and shot IDs
// are written on the engine thread and captured by value for Metal callbacks.
#include <objc/runtime.h>
#include <objc/message.h>
#include <SDL.h>
#include <stdarg.h>
#include <stdlib.h>

// QuartzCore uses this same monotonic timebase for MTLDrawable.presentedTime.
extern double CACurrentMediaTime(void);
#include <pthread.h>
#include <stdio.h>
#include <unistd.h>

int hp_frame, hp_shot, hp_target = -1, hp_capture, hp_gun_frame = -1, hp_killed;
static double now_ms(void) { return CACurrentMediaTime() * 1000.0; }

void hp_mark(const char *event, const char *format, ...) {
    if (!hp_shot) return;
    double t = now_ms();
    char detail[256];
    va_list ap;
    va_start(ap, format);
    vsnprintf(detail, sizeof(detail), format, ap);
    va_end(ap);
    fprintf(stderr, "HIT %d %d %.6f %s %s\n", hp_shot, hp_frame, t, event, detail);
}

static id (*original_next)(id, SEL);
static id next_drawable(id layer, SEL selector) {
    id drawable = original_next(layer, selector);
    int shot = hp_shot, frame = hp_frame;
    if (shot && drawable) {
        void (^record)(id) = ^(id d) {
            double t = ((double (*)(id, SEL))objc_msgSend)(d, sel_registerName("presentedTime"));
            fprintf(stderr, "HIT %d %d %.6f present\n", shot, frame, 1000.0 * t);
        };
        ((void (*)(id, SEL, void (^)(id)))objc_msgSend)(
            drawable, sel_registerName("addPresentedHandler:"), record);
    }
    return drawable;
}

static void *send_clicks(void *unused) {
    FILE *stream = fopen(getenv("HIT_INPUT"), "r");
    if (!stream) return NULL;
    int shot;
    while (fscanf(stream, "%d", &shot) == 1) {
        for (int down = 1; down >= 0; --down) {
            SDL_Event e = {0};
            e.type = down ? SDL_MOUSEBUTTONDOWN : SDL_MOUSEBUTTONUP;
            e.button.which = 0x48490000u + shot;
            e.button.button = SDL_BUTTON_LEFT;
            e.button.state = down ? SDL_PRESSED : SDL_RELEASED;
            e.button.clicks = 1;
            double t = now_ms();
            int result = SDL_PushEvent(&e);
            if (down) fprintf(stderr, "HIT %d 0 %.6f push %d\n", shot, t, result);
            if (down) usleep(35000);
        }
    }
    fclose(stream);
    return NULL;
}

__attribute__((constructor)) static void install(void) {
    Method method = class_getInstanceMethod(objc_getClass("CAMetalLayer"), sel_registerName("nextDrawable"));
    original_next = (void *)method_setImplementation(method, (IMP)next_drawable);
    pthread_t thread;
    if (pthread_create(&thread, NULL, send_clicks, NULL) == 0) pthread_detach(thread);
}
