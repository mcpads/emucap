// Compiled into a temporary headless entry by psp-render-queue.py.
#include "Common/GPU/FramebufferImage.h"
#include "Common/Serialize/Serializer.h"
#include "GPU/Common/FramebufferSnapshot.h"
#include "GPU/Common/FramebufferSnapshotData.h"
#include "GPU/Common/TextureCacheCommon.h"
#include <cmath>
#include <cstring>
#include <memory>

namespace {
using Draw::FramebufferDepth;
using Draw::FramebufferImage;

struct FramebufferRelease {
	void operator()(Draw::Framebuffer *fb) const { if (fb) fb->Release(); }
};
using Target = std::unique_ptr<Draw::Framebuffer, FramebufferRelease>;

#define QUEUE_REQUIRE(condition) do { if (!(condition)) { \
	fprintf(stderr, "attachment-failed line %d %s\n", __LINE__, #condition); return false; \
} } while (0)

class EmptyCache : public TextureCacheCommon {
public:
	using TextureCacheCommon::TextureCacheCommon;
	void ForgetLastTexture() override {}
	void *GetNativeTextureView(const TexCacheEntry *, bool) const override { return nullptr; }
	void BindTexture(TexCacheEntry *) override {}
	void Unbind() override {}
	void BuildTexture(TexCacheEntry *) override {}
	void ReleaseTexture(TexCacheEntry *, bool) override {}
	void ApplySamplerByKey(const SamplerCacheKey &) override {}
};

struct TestOwner : FramebufferManagerCommon {
	using FramebufferManagerCommon::FramebufferManagerCommon;
	VirtualFramebuffer *Current() { return currentRenderVfb_; }
	Draw::Framebuffer *Copy() { return currentFramebufferCopy_; }
	void SetMSAA(int level) { msaaLevel_ = level; }

	bool Start() {
		useBufferedRendering_ = true;
		auto *v = new VirtualFramebuffer{};
		vfbs_.push_back(v);
		v->fb_address = 0x04000000;
		v->fb_format = GE_FORMAT_8888;
		v->width = v->fb_stride = v->bufferWidth = v->renderWidth = v->drawnWidth = 64;
		v->height = v->bufferHeight = v->renderHeight = v->drawnHeight = 32;
		v->renderScaleFactor = 1;
		v->fbo = draw_->CreateFramebuffer({64, 32, 1, 1, 0, true, "snapshot-self"});
		currentRenderVfb_ = displayFramebuf_ = v;
		displayFramebufPtr_ = v->fb_address;
		displayStride_ = v->fb_stride;
		displayFormat_ = v->fb_format;
		return v->fbo != nullptr;
	}
};

struct AllocationProbe {
	int created = 0, alive = 0, failAt = 0, failUpload = 0, corruptRead = 0;
	FramebufferImage saved;

	struct Counted : Draw::Framebuffer {
		int *alive;
		explicit Counted(int *alive) : alive(alive) { ++*alive; }
		~Counted() override { --*alive; }
	};

	Draw::Framebuffer *CreateFramebuffer(const Draw::FramebufferDesc &) {
		return ++created == failAt ? nullptr : new Counted(&alive);
	}
	bool UploadFramebuffer(Draw::Framebuffer *, const FramebufferImage &image) {
		saved = image;
		return created != failUpload;
	}
	bool CaptureFramebuffer(Draw::Framebuffer *, FramebufferImage &image) {
		image = saved;
		if (created == corruptRead)
			image.color[0] ^= 1;
		return true;
	}
};

bool CheckGraph(const std::vector<uint8_t> &saved) {
	using namespace FramebufferState;
	Graph g;
	QUEUE_REQUIRE(g.Decode(saved.data(), saved.size()));
	QUEUE_REQUIRE(g.images.size() == 2 && g.current == 1 && g.display == 1 && g.copy == 2);
	QUEUE_REQUIRE(g.primary[0].v.fbo == nullptr && g.temporary[0].image == g.copy);
	std::vector<uint8_t> bytes;
	QUEUE_REQUIRE(g.Encode(bytes) && bytes == saved);
	for (size_t n : {size_t(1), saved.size() / 2, saved.size() - 1})
		QUEUE_REQUIRE(!g.Decode(bytes.data(), n));
	bytes[bytes.size() - 9] ^= 1;
	QUEUE_REQUIRE(!g.Decode(bytes.data(), bytes.size()));
	QUEUE_REQUIRE(g.Encode(bytes) && bytes == saved);

	auto bad = [&](auto mutate) {
		auto invalid = g;
		mutate(invalid);
		return !invalid.Encode(bytes) && bytes == saved;
	};
	QUEUE_REQUIRE(bad([](Graph &r) { r.display = 2; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.primary.front().image = 0; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.primary.front().v.renderWidth++; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.primary.front().v.fb_format = GE_FORMAT_INVALID; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.primary.front().v.last_frame_render = r.flips + 1; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.copy = 1; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.temporary.front().image = 1; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.temporary.front().reason = TempFBO::STENCIL; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.temporary.push_back(r.temporary.front()); }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.images.push_back(r.images.back()); }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.images.front().samples = 2; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.images.front().width = UINT32_MAX; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.images.front().format = FramebufferDepth(55); }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.previousIndex = 1; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.output = 2; }));
	QUEUE_REQUIRE(bad([](Graph &r) { r.source = UINT32_MAX; }));

	// A repeated pass holds references to one resource. The ring owns
	// independent images and the output is a non-owning alias.
	auto temporal = g;
	temporal.images.resize(6, g.images.back());
	temporal.post = {3, 4, 3};
	temporal.history = {5, 6};
	temporal.previousIndex = 1;
	temporal.output = 6;
	QUEUE_REQUIRE(temporal.Encode(bytes) && temporal.Decode(bytes.data(), bytes.size()));
	temporal.history[1] = 3;
	QUEUE_REQUIRE(!temporal.Valid());
	AllocationProbe probe;
	std::vector<FramebufferState::Resource> pending;
	for (auto *point : {&probe.failAt, &probe.failUpload, &probe.corruptRead}) {
		*point = 2;
		probe.created = 0;
		QUEUE_REQUIRE(!PrepareImages(probe, g.images, pending));
		QUEUE_REQUIRE(probe.created == 2 && !probe.alive && pending.empty());
		*point = 0;
	}
	QUEUE_REQUIRE(PrepareImages(probe, g.images, pending) && probe.alive == 2);
	pending.clear();
	QUEUE_REQUIRE(probe.alive == 0);
	fprintf(stderr, "attachment-graph bounds=passed allocation=passed upload=passed verification=passed\n");
	return true;
}

// Exercise the same measure/write loop and renderer record as SaveStart.
// Revoke admission after measurement. Even a second successful readback
// would be wrong if it observed a different target from the measured one.
struct StateProbe {
	TestOwner &owner;
	FramebufferSnapshot renderer;
	int measures = 0, writes = 0;

	void DoState(PointerWrap &p) {
		const auto mode = p.mode;
		measures += mode == p.MODE_MEASURE;
		writes += mode == p.MODE_WRITE;
		if (!renderer.Transfer(&owner, p)) {
			p.SetError(p.ERROR_FAILURE);
			return;
		}
		uint32_t body = 0x12345678;
		p.DoVoid(&body, sizeof(body));
		if (mode == p.MODE_MEASURE)
			owner.SetMSAA(1);
		if (mode == p.MODE_WRITE)
			renderer.FinishWrite(*p.GetPPtr());
	}
};

bool CheckCapture(TestOwner &owner, const std::vector<uint8_t> &reference) {
	StateProbe state{owner};
	std::vector<uint8_t> stream;
	QUEUE_REQUIRE(CChunkFileReader::MeasureAndSavePtr(state, &stream) == CChunkFileReader::ERROR_NONE);
	QUEUE_REQUIRE(state.measures == 1 && state.writes == 1);
	QUEUE_REQUIRE(stream.size() == reference.size() + 16);
	QUEUE_REQUIRE(std::memcmp(stream.data() + 4, reference.data(), reference.size()) == 0);

	StateProbe unsupported{owner};
	QUEUE_REQUIRE(CChunkFileReader::Save(Path("rejected.ppst"), "", "test", unsupported) == CChunkFileReader::ERROR_BROKEN_STATE);
	QUEUE_REQUIRE(unsupported.measures == 1 && unsupported.writes == 0);
	QUEUE_REQUIRE(!unsupported.renderer.Prepare(&owner, reference.data(), reference.size()));
	owner.SetMSAA(0);
	fprintf(stderr, "attachment-save immutable=passed unsupported-msaa=refused\n");
	return true;
}

bool CheckSelfTexture(Draw::DrawContext *draw) {
	EmptyCache cache(draw, nullptr);
	TestOwner owner(draw);
	owner.SetTextureCache(&cache);
	QUEUE_REQUIRE(owner.Start());
	using Draw::RPAction;
	auto clear = [&](uint32_t color, float z) {
		draw->BindFramebufferAsRenderTarget(owner.Current()->fbo, {RPAction::CLEAR, RPAction::CLEAR,
			RPAction::CLEAR, color, z, 255}, "self-clear");
		draw->Clear(Draw::Aspect::COLOR_BIT | Draw::Aspect::DEPTH_BIT | Draw::Aspect::STENCIL_BIT,
			color, z, 255);
	};
	auto bind = [&] { return owner.BindFramebufferAsColorTexture(0, owner.Current(), BINDFBCOLOR_MAY_COPY, 0); };
	clear(0xff442211, 0.25f);
	QUEUE_REQUIRE(bind() && owner.Copy());
	FramebufferImage copyA, currentB, mutated, actual;
	QUEUE_REQUIRE(draw->CaptureFramebuffer(owner.Copy(), copyA));
	clear(0xff102040, 0.75f);
	QUEUE_REQUIRE(draw->CaptureFramebuffer(owner.Current()->fbo, currentB));
	QUEUE_REQUIRE(copyA.color != currentB.color);

	FramebufferSnapshot snapshot;
	std::vector<uint8_t> record;
	QUEUE_REQUIRE(snapshot.Capture(&owner, record) && CheckGraph(record));
	QUEUE_REQUIRE(CheckCapture(owner, record));
	auto *old = owner.Current();
	clear(0xffbbccdd, 0.5f);
	QUEUE_REQUIRE(draw->CaptureFramebuffer(old->fbo, mutated));
	QUEUE_REQUIRE(!snapshot.Prepare(&owner, record.data(), record.size() - 1));
	QUEUE_REQUIRE(!FramebufferSnapshot::Applying(&owner) && old == owner.Current());
	QUEUE_REQUIRE(draw->CaptureFramebuffer(old->fbo, actual) && actual == mutated);

	FramebufferState::Graph other;
	QUEUE_REQUIRE(other.Decode(record.data(), record.size()));
	std::vector<uint8_t> wrong;
	other.profile[0] ^= 1;
	QUEUE_REQUIRE(other.Encode(wrong) && !snapshot.Prepare(&owner, wrong.data(), wrong.size()));
	other.profile[0] ^= 1;
	other.primary[0].v.fb_address = UINT32_MAX - 123;
	QUEUE_REQUIRE(other.Encode(wrong) && !snapshot.Prepare(&owner, wrong.data(), wrong.size()));
	QUEUE_REQUIRE(old == owner.Current() && draw->CaptureFramebuffer(old->fbo, actual) && actual == mutated);
	{
		FramebufferSnapshot abandoned;
		QUEUE_REQUIRE(abandoned.Prepare(&owner, record.data(), record.size()));
		QUEUE_REQUIRE(FramebufferSnapshot::Applying(&owner) && !snapshot.Prepare(&owner, record.data(), record.size()));
	}
	QUEUE_REQUIRE(!FramebufferSnapshot::Applying(&owner) && old == owner.Current());
	QUEUE_REQUIRE(snapshot.Prepare(&owner, record.data(), record.size()) && old == owner.Current());
	snapshot.Install();
	QUEUE_REQUIRE(!FramebufferSnapshot::Applying(&owner) && old != owner.Current());
	QUEUE_REQUIRE(draw->CaptureFramebuffer(owner.Current()->fbo, actual) && actual == currentB);
	// Direct diagnostic readback ends the active render pass.
	owner.RebindFramebuffer("resume after diagnostic read");
	QUEUE_REQUIRE(bind() && owner.Copy() == owner.GetTempFBO(TempFBO::COPY, 64, 32));
	QUEUE_REQUIRE(draw->CaptureFramebuffer(owner.Copy(), actual) && actual == copyA);
	// This is the invalidation invoked by GPUCommonHW::Execute_TexFlush.
	owner.DiscardFramebufferCopy();
	QUEUE_REQUIRE(!owner.Copy() && bind());
	QUEUE_REQUIRE(draw->CaptureFramebuffer(owner.Copy(), actual) && actual.color == currentB.color);
	fprintf(stderr, "attachment-self-texture before-flush=A after-flush=B ownership=passed\n");
	return true;
}

bool CheckAttachment(Draw::DrawContext *draw, int w, int h, bool z) {
	Draw::FramebufferDesc desc{w, h, 1, 1, 0, z, "snapshot-test"};
	Target live(draw->CreateFramebuffer(desc));
	QUEUE_REQUIRE(live);
	using Draw::RPAction;
	const auto action = z ? RPAction::CLEAR : RPAction::DONT_CARE;
	draw->BindFramebufferAsRenderTarget(live.get(), {RPAction::CLEAR, action, action, 0xff804020, 0.25f, 231}, "snapshot-clear");
	if (z)
		draw->Clear(Draw::Aspect::COLOR_BIT | Draw::Aspect::DEPTH_BIT | Draw::Aspect::STENCIL_BIT, 0xff804020, 0.25f, 231);
	FramebufferImage pattern;
	QUEUE_REQUIRE(draw->CaptureFramebuffer(live.get(), pattern));
	QUEUE_REQUIRE(pattern.Valid() && pattern.width == (unsigned)w && pattern.height == (unsigned)h);
	QUEUE_REQUIRE(z == (pattern.format != FramebufferDepth::ColorOnly));
	for (size_t i = 0; i < pattern.color.size(); ++i) {
		pattern.color[i] = 0x9e3779b9u * (i + 1);
		const uint32_t stencil = (uint32_t(i) * 97) & 255;
		uint32_t raw = (uint32_t(i) * 7919u) & 0xffffff;
		if (i == 1) raw = 0xffffff;
		if (pattern.format == FramebufferDepth::D24S8)
			pattern.depth[i] = raw | (stencil << 24);
		else if (pattern.format == FramebufferDepth::GL24PackedS8)
			pattern.depth[i] = (raw << 8) | stencil;
		else if (z) {
			const float depth = float(raw) / 16777215.0f;
			std::memcpy(&pattern.depth[i * 2], &depth, 4);
			pattern.depth[i * 2 + 1] = stencil;
		}
	}

	QUEUE_REQUIRE(pattern.Valid() && draw->UploadFramebuffer(live.get(), pattern));
	FramebufferImage reference;
	QUEUE_REQUIRE(draw->CaptureFramebuffer(live.get(), reference));
	QUEUE_REQUIRE(reference.Valid() && reference.color == pattern.color);
	if (z) {
		QUEUE_REQUIRE(reference.depth.size() == pattern.depth.size());
		QUEUE_REQUIRE(reference.depth[1] != reference.depth[2]);
		QUEUE_REQUIRE(reference.depth[0] == 0);
		if (pattern.format == FramebufferDepth::D24S8 || pattern.format == FramebufferDepth::GL24PackedS8) {
			QUEUE_REQUIRE(pattern.depth == reference.depth);
		} else {
			for (size_t i = 0; i < pattern.depth.size(); i += 2) {
				float expected = 0.0f, observed = 0.0f;
				std::memcpy(&expected, &pattern.depth[i], 4);
				std::memcpy(&observed, &reference.depth[i], 4);
				QUEUE_REQUIRE(std::abs(expected - observed) <= 1.0f / 8388608.0f);
				QUEUE_REQUIRE(pattern.depth[i + 1] == reference.depth[i + 1]);
			}
		}
	}
	FramebufferImage changed = reference;
	for (auto &pixel : changed.color) pixel = ~pixel;
	for (auto &word : changed.depth) word = 0;
	QUEUE_REQUIRE(draw->UploadFramebuffer(live.get(), changed));
	FramebufferImage actual;
	QUEUE_REQUIRE(draw->CaptureFramebuffer(live.get(), actual) && actual == changed);
	for (int pass = 0; pass < 8; ++pass) {
		Target fresh(draw->CreateFramebuffer(desc));
		QUEUE_REQUIRE(fresh && draw->UploadFramebuffer(fresh.get(), reference));
		QUEUE_REQUIRE(draw->CaptureFramebuffer(fresh.get(), actual));
		QUEUE_REQUIRE(actual == reference);
		live.swap(fresh);
	}
	changed = reference;
	changed.color.pop_back();
	QUEUE_REQUIRE(!draw->UploadFramebuffer(live.get(), changed));
	changed = reference;
	changed.samples = 4;
	QUEUE_REQUIRE(!draw->UploadFramebuffer(live.get(), changed));
	changed = reference;
	changed.layers = 2;
	QUEUE_REQUIRE(!draw->UploadFramebuffer(live.get(), changed));
	changed = reference;
	changed.format = FramebufferDepth(99);
	QUEUE_REQUIRE(!draw->UploadFramebuffer(live.get(), changed));
	if (z) {
		changed = reference;
		changed.depth.pop_back();
		QUEUE_REQUIRE(!draw->UploadFramebuffer(live.get(), changed));
	}
	QUEUE_REQUIRE(draw->CaptureFramebuffer(live.get(), actual) && actual == reference);
	fprintf(stderr, "attachment-roundtrip %dx%d format=%u cycles=8\n", w, h, unsigned(reference.format));
	return true;
}

int RunFramebufferTest(Draw::DrawContext *draw) {
	if (!draw || FramebufferImage::Size(0, 1, FramebufferDepth::ColorOnly, 1, 1) ||
		FramebufferImage::Size(0xffffffff, 0xffffffff, FramebufferDepth::D24S8, 1, 1) ||
		FramebufferImage::Size(8192, 8192, FramebufferDepth::D32FS8, 1, 1))
		return 2;
	draw->BeginFrame(Draw::DebugFlags::NONE);
	const bool ok = CheckAttachment(draw, 257, 129, false) &&
		CheckAttachment(draw, 257, 129, true) && CheckAttachment(draw, 960, 544, true) &&
		CheckSelfTexture(draw);
	EndDrawFrame(draw);
	if (!ok)
		return 1;
	fprintf(stderr, "attachment-tests passed\n");
	return 0;
}
}  // namespace
