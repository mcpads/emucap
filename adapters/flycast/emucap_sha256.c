#include "deps/libjuice/src/picohash.h"
#include <stdlib.h>

void *emucap_sha256_create(void) {
  picohash_ctx_t *ctx = malloc(sizeof(*ctx));
  if (ctx)
    picohash_init_sha256(ctx);
  return ctx;
}
void emucap_sha256_update(void *ctx, const void *data, size_t size) { picohash_update(ctx, data, size); }
void emucap_sha256_final(void *ctx, unsigned char *digest) { picohash_final(ctx, digest); }
