// Standalone probe of the same routines used by thin3d_d3d11.cpp.
// Compile with the patched PPSSPP root on the include path and link d3d11.
#include "Common/GPU/D3D11/FramebufferTransfer.h"
#include <cstdio>
#include <vector>

using Microsoft::WRL::ComPtr;

#define CHECK_RESULT(test) do { if (!(test)) { \
	std::fprintf(stderr, "failed line %d %s\n", __LINE__, #test); return 1; \
} } while (0)

struct Target {
	ComPtr<ID3D11Texture2D> color, depth;
	ComPtr<ID3D11RenderTargetView> rtv;
	ComPtr<ID3D11DepthStencilView> dsv;

	bool Init(ID3D11Device *device, UINT w, UINT h) {
		D3D11_TEXTURE2D_DESC desc{};
		desc.Width = w;
		desc.Height = h;
		desc.MipLevels = desc.ArraySize = desc.SampleDesc.Count = 1;
		desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
		desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
		if (FAILED(device->CreateTexture2D(&desc, nullptr, &color)) ||
			FAILED(device->CreateRenderTargetView(color.Get(), nullptr, &rtv)))
			return false;
		desc.Format = DXGI_FORMAT_R24G8_TYPELESS;
		desc.BindFlags = D3D11_BIND_DEPTH_STENCIL | D3D11_BIND_SHADER_RESOURCE;
		D3D11_DEPTH_STENCIL_VIEW_DESC view{};
		view.Format = DXGI_FORMAT_D24_UNORM_S8_UINT;
		view.ViewDimension = D3D11_DSV_DIMENSION_TEXTURE2D;
		return SUCCEEDED(device->CreateTexture2D(&desc, nullptr, &depth)) &&
			SUCCEEDED(device->CreateDepthStencilView(depth.Get(), &view, &dsv));
	}
};

int main() {
	ComPtr<ID3D11Device> device;
	ComPtr<ID3D11DeviceContext> context;
	D3D_FEATURE_LEVEL level;
	CHECK_RESULT(SUCCEEDED(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, 0, nullptr, 0,
		D3D11_SDK_VERSION, &device, &level, &context)));
	std::printf("D3D11 feature level %x\n", (unsigned)level);
	Draw::D3DDepthPacking packing = Draw::D3DDepthPacking::Unknown;
	for (UINT width : {257u, 960u}) {
		const UINT height = width == 257 ? 129 : 544;
		Target live;
		CHECK_RESULT(live.Init(device.Get(), width, height));
		const float color[4] = {1, 0, 1, 1};
		context->ClearRenderTargetView(live.rtv.Get(), color);
		context->ClearDepthStencilView(live.dsv.Get(), D3D11_CLEAR_DEPTH | D3D11_CLEAR_STENCIL, 1, 53);
		auto read = [&](Target &t, Draw::FramebufferImage &image) {
			return Draw::CaptureD3D11(device.Get(), context.Get(), t.color.Get(), t.depth.Get(), width, height, packing, image);
		};
		auto write = [&](Target &t, const Draw::FramebufferImage &image) {
			return Draw::UploadD3D11(device.Get(), context.Get(), t.color.Get(), t.depth.Get(), width, height, packing, image);
		};
		Draw::FramebufferImage original;
		CHECK_RESULT(read(live, original) && original.Valid());
		std::printf("packing=%d\n", (int)packing);
		CHECK_RESULT(original.format == Draw::FramebufferDepth::D24S8);
		Draw::FramebufferImage pattern = original;
		for (size_t i = 0; i < pattern.color.size(); ++i) {
			if (original.color[i] != 0xffff00ff || original.depth[i] != 0x35ffffff)
				std::fprintf(stderr, "pixel %zu RGBA=%08x ZS=%08x\n", i, original.color[i], original.depth[i]);
			CHECK_RESULT(original.color[i] == 0xffff00ff && original.depth[i] == 0x35ffffff);
			pattern.color[i] = uint32_t(i * 0x9e3779b9u);
			pattern.depth[i] = uint32_t(i * 0x12479fe1u);
		}
		CHECK_RESULT(write(live, pattern));
		Draw::FramebufferImage reference;
		CHECK_RESULT(read(live, reference) && reference == pattern);
		CHECK_RESULT(write(live, original));
		for (int cycle = 0; cycle < 8; ++cycle) {
			Target fresh;
			CHECK_RESULT(fresh.Init(device.Get(), width, height));
			CHECK_RESULT(write(fresh, reference));
			Draw::FramebufferImage result;
			CHECK_RESULT(read(fresh, result) && result == reference);
			pattern.samples = 4;
			CHECK_RESULT(!write(fresh, pattern));
			CHECK_RESULT(read(fresh, result) && result == reference);
		}
		std::printf("D3D11 RGBA8/D24S8 %ux%u cycles=8 passed\n", width, height);
	}
	return 0;
}
