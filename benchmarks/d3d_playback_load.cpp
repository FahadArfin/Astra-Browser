// Fixed-rate offscreen D3D11 render workload for the playback contention check.
#define WIN32_LEAN_AND_MEAN
#include <d3d11.h>
#include <d3dcompiler.h>
#include <dxgi.h>
#include <wrl/client.h>

#include <chrono>
#include <cstdint>
#include <cstdio>
#include <stdexcept>
#include <thread>

namespace {
using Microsoft::WRL::ComPtr;
using Clock = std::chrono::steady_clock;
using namespace std::chrono_literals;

constexpr UINT kWidth = 960;
constexpr UINT kHeight = 540;
constexpr unsigned kPasses = 6;
constexpr auto kFramePeriod = 34ms;
constexpr auto kDuration = 5s;
constexpr char kShaders[] = R"(
cbuffer State : register(b0) { float phase; float3 padding; };
float4 vs_main(uint vertexId : SV_VertexID) : SV_Position {
    return float4(vertexId == 1 ? 3.0 : -1.0, vertexId == 2 ? -3.0 : 1.0, 0.0, 1.0);
}
float4 ps_main(float4 position : SV_Position) : SV_Target {
    float2 p = position.xy * float2(1.0 / 960.0, 1.0 / 540.0) - 0.5;
    float r = length(p);
    float wave = sin(42.0 * r - phase) * cos(17.0 * p.x + phase);
    float stripe = sin(19.0 * p.y + 4.0 * wave);
    return float4(0.5 + 0.25 * wave, 0.5 + 0.25 * stripe, saturate(1.1 - 1.5 * r), 0.2);
}
)";

void check(HRESULT code, const char* operation) {
    if (FAILED(code)) {
        std::fprintf(stderr, "%s failed (0x%08lx)\n", operation, static_cast<unsigned long>(code));
        throw std::runtime_error(operation);
    }
}

ComPtr<ID3DBlob> compile(const char* entry, const char* target) {
    ComPtr<ID3DBlob> bytes;
    check(D3DCompile(kShaders, sizeof kShaders - 1, nullptr, nullptr, nullptr, entry, target,
                     D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, bytes.GetAddressOf(), nullptr), entry);
    return bytes;
}
}  // namespace

int main() {
    try {
        ComPtr<ID3D11Device> device;
        ComPtr<ID3D11DeviceContext> context;
        check(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, 0, nullptr, 0,
                                D3D11_SDK_VERSION, device.GetAddressOf(), nullptr,
                                context.GetAddressOf()), "Create hardware device");

        ComPtr<IDXGIDevice> dxgi_device;
        check(device.As(&dxgi_device), "Query DXGI device");
        ComPtr<IDXGIAdapter> adapter;
        check(dxgi_device->GetAdapter(adapter.GetAddressOf()), "Get DXGI adapter");
        DXGI_ADAPTER_DESC adapter_desc{};
        check(adapter->GetDesc(&adapter_desc), "Describe DXGI adapter");
        const auto luid = (std::uint64_t(static_cast<std::uint32_t>(adapter_desc.AdapterLuid.HighPart)) << 32)
                        | adapter_desc.AdapterLuid.LowPart;

        const auto vs_bytes = compile("vs_main", "vs_4_0");
        const auto ps_bytes = compile("ps_main", "ps_4_0");
        ComPtr<ID3D11VertexShader> vertex;
        ComPtr<ID3D11PixelShader> pixel;
        check(device->CreateVertexShader(vs_bytes->GetBufferPointer(), vs_bytes->GetBufferSize(), nullptr,
                                         vertex.GetAddressOf()), "Create vertex shader");
        check(device->CreatePixelShader(ps_bytes->GetBufferPointer(), ps_bytes->GetBufferSize(), nullptr,
                                        pixel.GetAddressOf()), "Create pixel shader");

        D3D11_TEXTURE2D_DESC texture_desc{};
        texture_desc.Width = kWidth;
        texture_desc.Height = kHeight;
        texture_desc.MipLevels = texture_desc.ArraySize = texture_desc.SampleDesc.Count = 1;
        texture_desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        texture_desc.BindFlags = D3D11_BIND_RENDER_TARGET;
        ComPtr<ID3D11Texture2D> texture;
        ComPtr<ID3D11RenderTargetView> target;
        check(device->CreateTexture2D(&texture_desc, nullptr, texture.GetAddressOf()), "Create render target");
        check(device->CreateRenderTargetView(texture.Get(), nullptr, target.GetAddressOf()), "Create target view");

        D3D11_BUFFER_DESC params_desc{};
        params_desc.ByteWidth = 16;
        params_desc.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        ComPtr<ID3D11Buffer> params;
        check(device->CreateBuffer(&params_desc, nullptr, params.GetAddressOf()), "Create shader parameters");

        D3D11_BLEND_DESC blend_desc{};
        auto& layer = blend_desc.RenderTarget[0];
        layer.BlendEnable = TRUE;
        layer.SrcBlend = D3D11_BLEND_SRC_ALPHA;
        layer.DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
        layer.BlendOp = D3D11_BLEND_OP_ADD;
        layer.SrcBlendAlpha = D3D11_BLEND_ONE;
        layer.DestBlendAlpha = D3D11_BLEND_ZERO;
        layer.BlendOpAlpha = D3D11_BLEND_OP_ADD;
        layer.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL;
        ComPtr<ID3D11BlendState> blend;
        check(device->CreateBlendState(&blend_desc, blend.GetAddressOf()), "Create blend state");

        ComPtr<ID3D11Query> completion;
        const D3D11_QUERY_DESC query_desc{D3D11_QUERY_EVENT, 0};
        check(device->CreateQuery(&query_desc, completion.GetAddressOf()), "Create completion query");

        const D3D11_VIEWPORT viewport{0.0f, 0.0f, float(kWidth), float(kHeight), 0.0f, 1.0f};
        auto* view = target.Get();
        auto* constants = params.Get();
        context->RSSetViewports(1, &viewport);
        context->OMSetRenderTargets(1, &view, nullptr);
        context->OMSetBlendState(blend.Get(), nullptr, 0xffffffff);
        context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context->VSSetShader(vertex.Get(), nullptr, 0);
        context->PSSetShader(pixel.Get(), nullptr, 0);
        context->PSSetConstantBuffers(0, 1, &constants);

        const auto start = Clock::now();
        unsigned frames = 0;
        while (Clock::now() - start < kDuration) {
            const auto frame_start = Clock::now();
            const float black[4]{};
            context->ClearRenderTargetView(target.Get(), black);
            for (unsigned pass = 0; pass < kPasses; ++pass) {
                const float values[4]{frames * 0.11f + pass * 0.17f};
                context->UpdateSubresource(params.Get(), 0, nullptr, values, 0, 0);
                context->Draw(3, 0);
            }
            context->End(completion.Get());
            context->Flush();
            // Wait for each submitted batch, so a busy GPU cannot accumulate queued work.
            const auto completion_deadline = frame_start + 250ms;
            while (true) {
                const auto ready = context->GetData(completion.Get(), nullptr, 0, D3D11_ASYNC_GETDATA_DONOTFLUSH);
                check(ready, "Check render completion");
                if (ready == S_OK) {
                    break;
                }
                if (Clock::now() >= completion_deadline) {
                    throw std::runtime_error("Render did not complete in time");
                }
                std::this_thread::sleep_for(1ms);
            }
            ++frames;
            std::this_thread::sleep_until(frame_start + kFramePeriod);
        }
        const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - start);
        std::printf("{\"adapter_luid\":%llu,\"completed_frames\":%u,\"wall_ms\":%lld}\n",
                    static_cast<unsigned long long>(luid), frames, static_cast<long long>(elapsed.count()));
        return 0;
    } catch (const std::runtime_error& error) {
        std::fprintf(stderr, "%s\n", error.what());
        return 1;
    }
}
