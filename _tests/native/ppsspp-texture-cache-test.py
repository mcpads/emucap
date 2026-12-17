#!/usr/bin/env python3
"""Compile the pinned PPSSPP rehash, cache migration and eviction branches.

Pass GPU/Common/TextureCacheCommon.cpp from the patched checkout. Textures and
hashes are symbolic. Use psp-render-restore.py for actual guest pixels.
"""
import argparse
from pathlib import Path
import subprocess
import tempfile


def extract(source):
    rehash = source.index("bool rehash = (entry->status")
    begin = source.rindex("if (entryIter != cache_.end()) {", 0, rehash)
    # Skip shader replacement, upscaling and FBO overlap. A texture-only
    # match enters the exact primary/secondary selection code below.
    lookup = source[begin:source.index("// Check for dynamic CLUT status", begin)]
    choose = source.rindex("if (match) {", begin, rehash)
    lookup += source[choose:source.index("// No texture found when looking up the key", rehash)]
    start = source.index("void TextureCacheCommon::Decimate(")
    eviction = source[start:source.index("bool TextureCacheCommon::IsVideo(", start)]
    limits = "\n".join(line for line in source.splitlines()
                       if line.startswith(("#define TEXCACHE_", "#define TEXTURE_")))
    return limits + "\n" + SUPPORT + lookup + END_LOOKUP + eviction + CHECKS


SUPPORT = r'''
#include <cassert>
#include <cstdint>
#include <map>
#include <memory>
using u32 = uint32_t;
using u64 = uint64_t;
using s64 = int64_t;
#define PROFILE_THIS_SCOPE(...)
#define DEBUG_LOG(...)
#define VERBOSE_LOG(...)
#define WARN_LOG(...)
#define _dbg_assert_(cond) assert(cond)
namespace TexStatus { enum { RELIABLE=1, HASH_RECHECK=2, VIDEO=4, MANY_CLUT_VARIANTS=8 }; }
struct TexCacheEntry {
 int status=0, lastSyncDomain=-1, bufw=512, format=5, maxLevel=0, dim=9;
 u32 addr=0x1000, fullhash=0, cluthash=7, lastFrame=0;
 bool MatchesProperties(int d, int f, int m) const { return d==dim && f==format && m==maxLevel; }
 int EstimateTexMemoryUsage() const { return 1; }
};
struct {
 int getTextureWidth(int) { return 512; }
 int getTextureHeight(int) { return 32; }
 bool isModeThrough() { return false; }
} gstate;
struct { int textureSyncTimeDomain=100, curTextureWidth=0, curTextureHeight=0; } gstate_c;
struct {
 struct { int numTexturesChanged=0; } perFrame;
 struct { u32 numFlips=0; } totals;
} gpuStats;
enum class ReplacerDecimateMode { FORCE_PRESSURE, NEW_FRAME };
struct Replacer { void Decimate(ReplacerDecimateMode) {} };
static u32 memoryHash=1;
static int hashCalls=0;
static u32 ComputeTextureHash(Replacer &, u32, int, int, int, bool, TexCacheEntry *) {
 ++hashCalls;
 return memoryHash;
}
using TexCache = std::map<u64, std::unique_ptr<TexCacheEntry>>;
static constexpr u64 primaryKey = u64{0x1000} << 32;
static u64 secondary(u32 hash) { return hash | (u64{7} << 32); }
struct TextureCacheCommon {
 TexCache cache_, secondCache_;
 Replacer replacer_;
 int released=0, decimationCounter_=1;
 bool video=false;
 bool IsVideo(u32) const { return video; }
 void UpdateMaxSeenV(TexCacheEntry *, bool) {}
 void ForgetLastTexture() {}
 void ReleaseTexture(TexCacheEntry *entry, bool) { assert(entry); ++released; }
 TexCacheEntry *ApplyTextureFinish(TexCacheEntry *entry, bool) { assert(entry); return entry; }
 int CacheSizeEstimate() const { return (int)cache_.size(); }
 int SecondCacheSizeEstimate() const { return (int)secondCache_.size(); }
 void Decimate(const TexCacheEntry *, bool);
 TexCacheEntry *lookup() {
  const int w=512, h=32, bufw=512, dim=9, texFormat=5, maxLevel=0;
  const u32 texaddr=0x1000, cluthash=7;
  const bool swizzled=false, doBind=true;
  auto entryIter=cache_.find(primaryKey);
'''

END_LOOKUP = r'''
  // A framebuffer match can return before an ordinary rebuild. No
  // released unique_ptr may remain under this key at that boundary.
  assert(cache_.find(primaryKey) == cache_.end());
  return nullptr;
 }
};
'''

CHECKS = r'''
static TexCacheEntry *put(TexCache &cache, u64 key, u32 hash) {
 auto item=std::make_unique<TexCacheEntry>();
 item->fullhash=hash;
 auto result=cache.emplace(key,std::move(item));
 assert(result.second);
 return result.first->second.get();
}
int main() {
 TextureCacheCommon c;
 assert(!c.lookup());
 auto *original=put(c.cache_,primaryKey,3);
 auto *archived=put(c.secondCache_,secondary(1),1);
 archived->addr=0x2000;
 auto *twin=put(c.cache_,primaryKey+1,4);
 twin->cluthash=8;

 // Glyph A is promoted and C moves out. Repeated draws must bind A.
 assert(c.lookup()==archived && archived->addr==0x1000);
 assert(c.cache_.at(primaryKey).get()==archived);
 assert(!c.secondCache_.count(secondary(1)));
 assert(c.secondCache_.at(secondary(3)).get()==original);
 assert(twin->status & TexStatus::HASH_RECHECK);
 assert(c.lookup()==archived);
 const int calls=hashCalls;
 for (int i=0;i<8;++i) assert(c.lookup()==archived);
 assert(hashCalls==calls && c.released==0);

 // Force a recheck inside the same sync domain and return to C.
 archived->status|=TexStatus::HASH_RECHECK;
 memoryHash=3;
 assert(c.lookup()==original && hashCalls==calls+1);
 assert(c.secondCache_.at(secondary(1)).get()==archived);
 assert(!(archived->status & TexStatus::HASH_RECHECK));

 // A property mismatch is a miss even when the hash matches.
 ++gstate_c.textureSyncTimeDomain;
 memoryHash=5;
 auto *wrong=put(c.secondCache_,secondary(5),5);
 wrong->dim=123;
 assert(!c.lookup());
 assert(c.secondCache_.at(secondary(5)).get()==wrong);
 assert(c.secondCache_.at(secondary(3)).get()==original);

 // A duplicate old hash must release its GPU resource exactly once.
 put(c.cache_,primaryKey,3);
 memoryHash=6;
 assert(!c.lookup() && c.released==1);
 assert(c.secondCache_.at(secondary(3)).get()==original);

 // The current pin evicts old entries under pressure. A protected
 // entry must survive, even in the secondary cache.
 gpuStats.totals.numFlips=1000;
 c.Decimate(archived,true);
 assert(c.cache_.empty() && c.secondCache_.size()==1);
 assert(c.secondCache_.at(secondary(1)).get()==archived && c.released==4);

 // A video frame bypasses hashing and cannot promote a secondary entry.
 auto *frame=put(c.cache_,primaryKey,1);
 frame->status=TexStatus::VIDEO;
 frame->lastSyncDomain=gstate_c.textureSyncTimeDomain;
 c.video=true;
 memoryHash=1;
 const int prior=hashCalls;
 assert(!c.lookup() && hashCalls==prior && c.released==5);
 assert(c.secondCache_.at(secondary(1)).get()==archived);
}
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ppsspp-texture-cache-") as directory:
        path = Path(directory)
        (path / "test.cpp").write_text(extract(args.source.read_text()))
        subprocess.run(["c++", "-std=c++17", "-fsanitize=address,undefined",
                        str(path / "test.cpp"), "-o", str(path / "test")], check=True)
        subprocess.run([str(path / "test")], check=True, timeout=30)
    print("PPSSPP texture cache promotion, repeated draws, invalidation and eviction passed")


if __name__ == "__main__":
    main()
