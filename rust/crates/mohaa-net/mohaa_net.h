#ifndef MOHAA_NET_H
#define MOHAA_NET_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct entityState_s;
typedef struct { uint64_t bits[3]; } mohaa_net_field_mask;
/* Only the fields sent by the selected protocol require initialized bytes. */
mohaa_net_field_mask mohaa_net_changed_field_mask(
    const struct entityState_s *old_state, const struct entityState_s *new_state,
    int32_t protocol_version);

#ifdef __cplusplus
}
#endif
#endif
