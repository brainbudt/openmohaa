#ifndef MOHAA_RUST_SIM_H
#define MOHAA_RUST_SIM_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif

/* Handles belong to their creating subsystem. Calls on a handle must be
 * serialized. Free accepts NULL. Keys are identities and are never dereferenced.
 * Index and emitter slots are 1-based; zero denotes a missing entry.
 * Frontier and effect nodes must be nonzero. Archive calls use the game thread.
 * PVS spans contain bytes and count clusters respectively. Bounds arguments
 * point to three floats each; supply two distinct writable output vectors. */
typedef struct MohaaSimIndex MohaaSimIndex;
typedef struct MohaaSimFrontier MohaaSimFrontier;
typedef struct MohaaSimEmitters MohaaSimEmitters;
typedef struct MohaaSimEffects MohaaSimEffects;

MohaaSimIndex *mohaa_sim_index_new(void);
void mohaa_sim_index_free(MohaaSimIndex *p);
MohaaSimFrontier *mohaa_sim_frontier_new(void);
void mohaa_sim_frontier_free(MohaaSimFrontier *p);
MohaaSimEmitters *mohaa_sim_emitters_new(void);
void mohaa_sim_emitters_free(MohaaSimEmitters *p);
MohaaSimEffects *mohaa_sim_effects_new(void);
void mohaa_sim_effects_free(MohaaSimEffects *p);
int32_t mohaa_sim_index_get(const MohaaSimIndex *p, uintptr_t key);
int32_t mohaa_sim_index_intern(MohaaSimIndex *p, uintptr_t key, int32_t slot);
void mohaa_sim_index_set(MohaaSimIndex *p, uintptr_t key, int32_t slot);
void mohaa_sim_index_remove_slot(MohaaSimIndex *p, int32_t slot, int32_t last, int32_t swap);
void mohaa_sim_frontier_put(MohaaSimFrontier *p, uintptr_t key, float cost);
uintptr_t mohaa_sim_frontier_pop(MohaaSimFrontier *p);
void mohaa_sim_frontier_remove(MohaaSimFrontier *p, uintptr_t key);
void mohaa_sim_frontier_clear(MohaaSimFrontier *p);
void mohaa_sim_emitters_register(MohaaSimEmitters *p, uintptr_t model, int32_t slot);
void mohaa_sim_emitters_clear(MohaaSimEmitters *p);
int32_t mohaa_sim_emitters_next(const MohaaSimEmitters *p, uintptr_t model, int32_t after);
uintptr_t mohaa_sim_effects_post(MohaaSimEffects *p, int32_t entity, int32_t time, uintptr_t node);
uintptr_t mohaa_sim_effects_pop(MohaaSimEffects *p, int32_t entity, int32_t time);
int32_t mohaa_sim_effects_due(const MohaaSimEffects *p, int32_t entity, int32_t time);
int32_t mohaa_sim_archive_intern(uintptr_t owner, uintptr_t key, int32_t slot);
int32_t mohaa_sim_archive_get(uintptr_t owner, uintptr_t key);
void mohaa_sim_archive_close(uintptr_t owner);
int32_t mohaa_sim_listener_after_tail(int32_t time, int32_t tail);
int32_t mohaa_sim_visible(const uint8_t *row, size_t bytes, const int32_t *clusters, size_t count, int32_t last);
void mohaa_sim_trace_bounds(const float *start, const float *end, const float *mins, const float *maxs,
                            const float *impact, float fraction, int32_t startsolid, int32_t allsolid,
                            int32_t deep, float *lo, float *hi);

#if defined(__APPLE__)
/* dyld pins modules containing TLS, including Rust's standard library. Both
 * game modules obtain this immutable dispatch table from the main executable. */
typedef struct MohaaSimApi {
    __typeof__(&mohaa_sim_index_new) index_new;
    __typeof__(&mohaa_sim_index_free) index_free;
    __typeof__(&mohaa_sim_frontier_new) frontier_new;
    __typeof__(&mohaa_sim_frontier_free) frontier_free;
    __typeof__(&mohaa_sim_emitters_new) emitters_new;
    __typeof__(&mohaa_sim_emitters_free) emitters_free;
    __typeof__(&mohaa_sim_effects_new) effects_new;
    __typeof__(&mohaa_sim_effects_free) effects_free;
    __typeof__(&mohaa_sim_index_get) index_get;
    __typeof__(&mohaa_sim_index_intern) index_intern;
    __typeof__(&mohaa_sim_index_set) index_set;
    __typeof__(&mohaa_sim_index_remove_slot) index_remove_slot;
    __typeof__(&mohaa_sim_frontier_put) frontier_put;
    __typeof__(&mohaa_sim_frontier_pop) frontier_pop;
    __typeof__(&mohaa_sim_frontier_remove) frontier_remove;
    __typeof__(&mohaa_sim_frontier_clear) frontier_clear;
    __typeof__(&mohaa_sim_emitters_register) emitters_register;
    __typeof__(&mohaa_sim_emitters_clear) emitters_clear;
    __typeof__(&mohaa_sim_emitters_next) emitters_next;
    __typeof__(&mohaa_sim_effects_post) effects_post;
    __typeof__(&mohaa_sim_effects_pop) effects_pop;
    __typeof__(&mohaa_sim_effects_due) effects_due;
    __typeof__(&mohaa_sim_archive_intern) archive_intern;
    __typeof__(&mohaa_sim_archive_get) archive_get;
    __typeof__(&mohaa_sim_archive_close) archive_close;
    __typeof__(&mohaa_sim_listener_after_tail) listener_after_tail;
    __typeof__(&mohaa_sim_visible) visible;
    __typeof__(&mohaa_sim_trace_bounds) trace_bounds;
} MohaaSimApi;

#if defined(GAME_DLL) || defined(CGAME_DLL)
#include <dlfcn.h>
static inline const MohaaSimApi *MohaaSimHost(void)
{
#ifdef __cplusplus
    static const MohaaSimApi *const api =
#else
    const MohaaSimApi *api =
#endif
        (const MohaaSimApi *)dlsym(RTLD_MAIN_ONLY, "MohaaSimHostApiV1");
    return api;
}
#define MOHAA_SIM_AVAILABLE() (MohaaSimHost() != NULL)
#define mohaa_sim_index_new (MohaaSimHost()->index_new)
#define mohaa_sim_index_free (MohaaSimHost()->index_free)
#define mohaa_sim_frontier_new (MohaaSimHost()->frontier_new)
#define mohaa_sim_frontier_free (MohaaSimHost()->frontier_free)
#define mohaa_sim_emitters_new (MohaaSimHost()->emitters_new)
#define mohaa_sim_emitters_free (MohaaSimHost()->emitters_free)
#define mohaa_sim_effects_new (MohaaSimHost()->effects_new)
#define mohaa_sim_effects_free (MohaaSimHost()->effects_free)
#define mohaa_sim_index_get (MohaaSimHost()->index_get)
#define mohaa_sim_index_intern (MohaaSimHost()->index_intern)
#define mohaa_sim_index_set (MohaaSimHost()->index_set)
#define mohaa_sim_index_remove_slot (MohaaSimHost()->index_remove_slot)
#define mohaa_sim_frontier_put (MohaaSimHost()->frontier_put)
#define mohaa_sim_frontier_pop (MohaaSimHost()->frontier_pop)
#define mohaa_sim_frontier_remove (MohaaSimHost()->frontier_remove)
#define mohaa_sim_frontier_clear (MohaaSimHost()->frontier_clear)
#define mohaa_sim_emitters_register (MohaaSimHost()->emitters_register)
#define mohaa_sim_emitters_clear (MohaaSimHost()->emitters_clear)
#define mohaa_sim_emitters_next (MohaaSimHost()->emitters_next)
#define mohaa_sim_effects_post (MohaaSimHost()->effects_post)
#define mohaa_sim_effects_pop (MohaaSimHost()->effects_pop)
#define mohaa_sim_effects_due (MohaaSimHost()->effects_due)
#define mohaa_sim_archive_intern (MohaaSimHost()->archive_intern)
#define mohaa_sim_archive_get (MohaaSimHost()->archive_get)
#define mohaa_sim_archive_close (MohaaSimHost()->archive_close)
#define mohaa_sim_listener_after_tail (MohaaSimHost()->listener_after_tail)
#define mohaa_sim_visible (MohaaSimHost()->visible)
#define mohaa_sim_trace_bounds (MohaaSimHost()->trace_bounds)
#endif
#endif

#ifndef MOHAA_SIM_AVAILABLE
#define MOHAA_SIM_AVAILABLE() 1
#endif

#ifdef __cplusplus
}

// ScriptVM owns the inline array. A handler can move, clear, or replace
// the Event's current data without transferring ownership of that array.
struct MohaaScriptInlineArgs {
    const void *inlineStorage;
};

/* Engine containers may be copied. A copy builds its own transient index. */
class MohaaSimIndexCache {
public:
    MohaaSimIndex *index = nullptr;
    MohaaSimIndexCache() = default;
    MohaaSimIndexCache(const MohaaSimIndexCache&) {}
    MohaaSimIndexCache& operator=(const MohaaSimIndexCache&) { Reset(); return *this; }
    ~MohaaSimIndexCache() { Reset(); }
    void Reset() { if (index) mohaa_sim_index_free(index); index = nullptr; }
};
#endif
#endif
