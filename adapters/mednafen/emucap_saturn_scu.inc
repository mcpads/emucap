// Included after the native A/B/C bus reader functions in scu.inc.
struct ScuObservedTransfer {
 uint32 source = 0, destination = 0, word = 0;
 uint64 source_ordinal = 0;
 bool qualified = false, buffered = false;
};
static ScuObservedTransfer ScuObserved[3];
static uint64 ScuReads, ScuWrites;
static bool ScuWordsValid = true;
static ScuWordObserver ScuWordHook;
static sha256_hasher ScuWordHash;

void emucap_scu_observe_words(ScuWordObserver hook) {
 ScuWordHook = hook;
 ScuWordHash.reset();
}
static void ScuNewEpoch() {
 for(auto& level : ScuObserved) level = {};
 ScuReads = ScuWrites = 0;
 ScuWordsValid = true;
 ScuWordHash.reset();
}
ScuWordFence emucap_scu_word_fence() {
 bool idle = true;
 for(const auto& level : DMALevel) idle &= !level.Active;
 return {ScuReads, ScuWrites, ScuWordHash.digest(), ScuWordsValid, idle};
}
static void ScuEmitService(DMALevelS* d, bool write) {
 const unsigned level = static_cast<unsigned>(d - DMALevel);
 auto& o = ScuObserved[level];
 if (ScuReads >= UINT64_MAX - ScuWrites) { ScuWordsValid = false; return; }
 const uint64 ordinal = ScuReads + ScuWrites;
 if(write) ++ScuWrites;
 else { ++ScuReads; o.source_ordinal = ordinal; }
 if(!ScuWordHook) return;
 const auto pos = emucap_ss_joint_position();
 const auto& shared = emucap_ss_shared_window();
 if(!pos.valid || !shared.valid) { ScuWordsValid = false; return; }
 const ScuWordService row{ordinal,o.source_ordinal,pos.ordinal,shared.next,o.source,o.destination,o.word,level,write};
 for(uint64 v : std::array<uint64,9>{{ordinal,write,level,o.source_ordinal,o.source,o.destination,o.word,pos.ordinal,shared.next}})
  ScuWordHash.process_scalar(v);
 ScuWordHook(row);
}
static void ScuBeginTransfer(DMALevelS* d, uint32 ra, uint32 wa, uint32 count) {
 auto& o = ScuObserved[d-DMALevel];
 o = {};
 o.qualified = !d->TableReadFunc && d->ReadAdd && d->WriteAdd == 2 &&
               !(ra & 3) && !(wa & 3) && count && !(count & 3) &&
               ra >= 0x05a00000 && ra < 0x05a80000 && count <= 0x05a80000-ra &&
               wa >= 0x06000000 && wa < 0x06100000 && count <= 0x06100000-wa;
}
static void ScuReadWord(DMALevelS* d, uint32 addr, uint32 value) {
 auto& o = ScuObserved[d-DMALevel];
 if(!o.qualified) return;
 if(o.buffered) { ScuWordsValid = false; return; }
 o.source = addr;
 o.destination = d->CurWriteAddr;
 o.word = value;
 o.buffered = true;
 ScuEmitService(d, false);
}
static void ScuWriteWord(DMALevelS* d, uint32 addr, uint32 stored, unsigned width) {
 auto& o = ScuObserved[d-DMALevel];
 if(!o.qualified) return;
 if(!o.buffered || width != 4 || o.destination != addr || o.word != stored) {
  ScuWordsValid = false;
  return;
 }
 ScuEmitService(d, true);
 o.buffered = false;
}
