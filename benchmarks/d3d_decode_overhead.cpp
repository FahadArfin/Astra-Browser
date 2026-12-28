#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <initguid.h>
#include <d3d11.h>
#include <d3d12.h>
#include <d3d12video.h>
#include <dxgi1_4.h>
#include <dxva.h>
#include <psapi.h>
#include <wrl/client.h>

#include <bit>
#include <cstdio>
#include <cstdlib>
#include <cwchar>
#include <cwctype>

using Microsoft::WRL::ComPtr;

namespace {
constexpr UINT width = 1920;
constexpr UINT height = 1080;
constexpr DXGI_FORMAT format = DXGI_FORMAT_NV12;
constexpr DXGI_RATIONAL frame_rate{60, 1};
constexpr UINT bit_rate = 20'000'000;
constexpr DWORD settle_ms = 120;

void Check(HRESULT hr, const char* operation) {
    if (FAILED(hr)) {
        std::fprintf(stderr, "%s failed (0x%08lX)\n", operation,
                     static_cast<unsigned long>(hr));
        std::exit(EXIT_FAILURE);
    }
}

struct SystemLibrary {
    HMODULE module;

    explicit SystemLibrary(const wchar_t* name)
        : module(LoadLibraryExW(name, nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32)) {
        Check(module ? S_OK : HRESULT_FROM_WIN32(GetLastError()), "LoadLibraryExW");
    }

    SystemLibrary(const SystemLibrary&) = delete;
    SystemLibrary& operator=(const SystemLibrary&) = delete;
    ~SystemLibrary() { FreeLibrary(module); }

    template <typename Function>
    Function Proc(const char* name) const {
        FARPROC symbol = GetProcAddress(module, name);
        Check(symbol ? S_OK : HRESULT_FROM_WIN32(GetLastError()), name);
        return std::bit_cast<Function>(symbol);
    }
};

void Sample(const char* milestone) {
    Sleep(settle_ms);
    PROCESS_MEMORY_COUNTERS_EX2 memory{};
    memory.cb = sizeof(memory);
    const auto counters = reinterpret_cast<PROCESS_MEMORY_COUNTERS*>(&memory);
    if (!K32GetProcessMemoryInfo(GetCurrentProcess(), counters, sizeof(memory))) {
        Check(HRESULT_FROM_WIN32(GetLastError()), "K32GetProcessMemoryInfo (EX2)");
    }
    if (memory.cb != sizeof(memory) || !memory.PrivateWorkingSetSize) {
        Check(E_NOTIMPL, "PROCESS_MEMORY_COUNTERS_EX2 private working set");
    }
    std::printf("%s,%zu,%zu\n", milestone, memory.PrivateWorkingSetSize, memory.PrivateUsage);
}

void PrintAdapter(IDXGIAdapter1* adapter, FILE* stream) {
    DXGI_ADAPTER_DESC1 desc{};
    Check(adapter->GetDesc1(&desc), "IDXGIAdapter1::GetDesc1");
    std::fprintf(stream, "%08lX:%08lX %04X:%04X %ls%s\n",
                 static_cast<unsigned long>(desc.AdapterLuid.HighPart), desc.AdapterLuid.LowPart,
                 desc.VendorId, desc.DeviceId, desc.Description,
                 desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE ? " [software]" : "");
}

void ListAdapters(IDXGIFactory4* factory) {
    for (UINT index = 0;; ++index) {
        ComPtr<IDXGIAdapter1> adapter;
        const HRESULT hr = factory->EnumAdapters1(index, &adapter);
        if (hr == DXGI_ERROR_NOT_FOUND) return;
        Check(hr, "IDXGIFactory4::EnumAdapters1");
        PrintAdapter(adapter.Get(), stdout);
    }
}

bool ParseLuid(const wchar_t* text, LUID& luid) {
    if (wcslen(text) != 17 || text[8] != L':') return false;
    for (unsigned i = 0; i < 17; ++i) {
        if (i != 8 && !std::iswxdigit(text[i])) return false;
    }
    luid.HighPart = std::bit_cast<long>(wcstoul(text, nullptr, 16));
    luid.LowPart = wcstoul(text + 9, nullptr, 16);
    return true;
}

ComPtr<IDXGIAdapter1> SelectAdapter(IDXGIFactory4* factory, LUID luid) {
    ComPtr<IDXGIAdapter1> adapter;
    Check(factory->EnumAdapterByLuid(luid, IID_PPV_ARGS(&adapter)), "IDXGIFactory4::EnumAdapterByLuid");
    DXGI_ADAPTER_DESC1 desc{};
    Check(adapter->GetDesc1(&desc), "IDXGIAdapter1::GetDesc1");
    Check(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE ? E_NOTIMPL : S_OK, "Hardware adapter selection");
    PrintAdapter(adapter.Get(), stderr);
    return adapter;
}

void MeasureD3D11(IDXGIAdapter1* adapter, bool av1, bool single_threaded) {
    const SystemLibrary dll(L"d3d11.dll");
    const auto create_device = dll.Proc<decltype(&D3D11CreateDevice)>("D3D11CreateDevice");
    Sample("api_load");

    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    const D3D_FEATURE_LEVEL level = D3D_FEATURE_LEVEL_11_0;
    const UINT flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT |
                       (single_threaded ? D3D11_CREATE_DEVICE_SINGLETHREADED : 0);
    Check(create_device(adapter, D3D_DRIVER_TYPE_UNKNOWN, nullptr, flags, &level, 1,
                        D3D11_SDK_VERSION, &device, nullptr, &context), "D3D11CreateDevice");
    Sample("device");

    ComPtr<ID3D11VideoDevice> video;
    ComPtr<ID3D11VideoContext> video_context;
    Check(device.As(&video), "ID3D11VideoDevice");
    Check(context.As(&video_context), "ID3D11VideoContext");
    Sample("video_interfaces");

    const D3D11_VIDEO_DECODER_DESC desc{
        av1 ? D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0 : D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
        width, height, format};
    BOOL format_supported{};
    Check(video->CheckVideoDecoderFormat(&desc.Guid, format, &format_supported),
          "ID3D11VideoDevice::CheckVideoDecoderFormat");
    Check(format_supported ? S_OK : E_NOTIMPL, "D3D11 NV12 decoder format");
    UINT config_count{};
    Check(video->GetVideoDecoderConfigCount(&desc, &config_count),
          "ID3D11VideoDevice::GetVideoDecoderConfigCount");

    D3D11_VIDEO_DECODER_CONFIG config{};
    for (UINT index = 0; index < config_count; ++index) {
        D3D11_VIDEO_DECODER_CONFIG candidate{};
        Check(video->GetVideoDecoderConfig(&desc, index, &candidate),
              "ID3D11VideoDevice::GetVideoDecoderConfig");
        if (candidate.guidConfigBitstreamEncryption == DXVA_NoEncrypt &&
            (candidate.ConfigBitstreamRaw == 1 || (!av1 && candidate.ConfigBitstreamRaw == 2))) {
            config = candidate;
            if (av1 || candidate.ConfigBitstreamRaw == 2) break;
        }
    }
    Check(config.ConfigBitstreamRaw ? S_OK : E_NOTIMPL, "D3D11 unencrypted decode config");
    std::fprintf(stderr, "d3d11_config_raw=%u d3d11_min_render_targets=%hu\n",
                 config.ConfigBitstreamRaw, config.ConfigMinRenderTargetBuffCount);
    Sample("decode_support");

    ComPtr<ID3D11VideoDecoder> decoder;
    Check(video->CreateVideoDecoder(&desc, &config, &decoder),
          "ID3D11VideoDevice::CreateVideoDecoder");
    Sample("decoder");
}

void MeasureD3D12(IDXGIAdapter1* adapter, IDXGIAdapter1* second_adapter,
                  bool av1, bool unspecified_rate) {
    const SystemLibrary dll(L"d3d12.dll");
    const auto create_device = dll.Proc<decltype(&D3D12CreateDevice)>("D3D12CreateDevice");
    Sample("api_load");

    ComPtr<ID3D12Device> device;
    Check(create_device(adapter, D3D_FEATURE_LEVEL_11_0, IID_PPV_ARGS(&device)), "D3D12CreateDevice");
    Sample("device");

    ComPtr<ID3D12VideoDevice> video;
    Check(device.As(&video), "ID3D12VideoDevice");
    Sample("video_interfaces");

    D3D12_COMMAND_QUEUE_DESC queue_desc{};
    queue_desc.Type = D3D12_COMMAND_LIST_TYPE_VIDEO_DECODE;
    ComPtr<ID3D12CommandQueue> queue;
    Check(device->CreateCommandQueue(&queue_desc, IID_PPV_ARGS(&queue)),
          "ID3D12Device::CreateCommandQueue (VIDEO_DECODE)");
    Sample("decode_queue");

    ComPtr<ID3D12Fence> fence;
    Check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)), "ID3D12Device::CreateFence");
    Sample("fence");

    const D3D12_VIDEO_DECODE_CONFIGURATION configuration{
        av1 ? D3D12_VIDEO_DECODE_PROFILE_AV1_PROFILE0 : D3D12_VIDEO_DECODE_PROFILE_H264,
        D3D12_BITSTREAM_ENCRYPTION_TYPE_NONE, D3D12_VIDEO_FRAME_CODED_INTERLACE_TYPE_NONE};
    D3D12_FEATURE_DATA_VIDEO_DECODE_SUPPORT support{};
    support.Configuration = configuration;
    support.Width = width;
    support.Height = height;
    support.DecodeFormat = format;
    support.FrameRate = frame_rate;
    support.BitRate = bit_rate;
    Check(video->CheckFeatureSupport(D3D12_FEATURE_VIDEO_DECODE_SUPPORT, &support, sizeof(support)),
          "D3D12_FEATURE_VIDEO_DECODE_SUPPORT");
    Check(support.SupportFlags & D3D12_VIDEO_DECODE_SUPPORT_FLAG_SUPPORTED ? S_OK : E_NOTIMPL,
          "D3D12 NV12 decoder format");
    std::fprintf(stderr, "d3d12_tier=%u d3d12_config_flags=0x%X\n",
                 static_cast<unsigned>(support.DecodeTier), static_cast<unsigned>(support.ConfigurationFlags));
    Sample("decode_support");

    const D3D12_VIDEO_DECODER_DESC decoder_desc{0, configuration};
    ComPtr<ID3D12VideoDecoder> decoder;
    Check(video->CreateVideoDecoder(&decoder_desc, IID_PPV_ARGS(&decoder)),
          "ID3D12VideoDevice::CreateVideoDecoder");
    Sample("decoder");

    D3D12_VIDEO_DECODER_HEAP_DESC heap_desc{0, configuration, width, height, format,
        unspecified_rate ? DXGI_RATIONAL{} : frame_rate, unspecified_rate ? 0 : bit_rate, av1 ? 11u : 16u};
    D3D12_FEATURE_DATA_VIDEO_DECODER_HEAP_SIZE heap_size{};
    heap_size.VideoDecoderHeapDesc = heap_desc;
    const HRESULT heap_size_hr = video->CheckFeatureSupport(
        D3D12_FEATURE_VIDEO_DECODER_HEAP_SIZE, &heap_size, sizeof(heap_size));
    std::fprintf(stderr, "heap_size_hr=0x%08lX heap_l0_bytes=%llu heap_l1_bytes=%llu dpb=%u rate=%u/%u bitrate=%u\n",
                 static_cast<unsigned long>(heap_size_hr), heap_size.MemoryPoolL0Size,
                 heap_size.MemoryPoolL1Size, heap_desc.MaxDecodePictureBufferCount,
                 heap_desc.FrameRate.Numerator, heap_desc.FrameRate.Denominator, heap_desc.BitRate);
    Sample("heap_size_query");

    ComPtr<ID3D12VideoDecoderHeap> heap;
    Check(video->CreateVideoDecoderHeap(&heap_desc, IID_PPV_ARGS(&heap)),
          "ID3D12VideoDevice::CreateVideoDecoderHeap");
    Sample("decoder_heap");

    if (second_adapter) {
        {
            ComPtr<ID3D12Device> second_device;
            Check(create_device(second_adapter, D3D_FEATURE_LEVEL_11_0, IID_PPV_ARGS(&second_device)),
                  "D3D12CreateDevice on second adapter");
            Sample("second_device");
            ComPtr<ID3D12VideoDevice> second_video;
            Check(second_device.As(&second_video), "ID3D12VideoDevice on second adapter");
            Check(second_video->CheckFeatureSupport(D3D12_FEATURE_VIDEO_DECODE_SUPPORT, &support, sizeof(support)),
                  "D3D12_FEATURE_VIDEO_DECODE_SUPPORT on second adapter");
            Check(support.SupportFlags & D3D12_VIDEO_DECODE_SUPPORT_FLAG_SUPPORTED ? S_OK : E_NOTIMPL,
                  "D3D12 NV12 decoder format on second adapter");
            Sample("second_video_probe");
        }
        Sample("second_device_released");
    }
}
}

int wmain(int argc, wchar_t* argv[]) {
    const bool list = argc == 2 && wcscmp(argv[1], L"list") == 0;
    const bool measure = argc == 4 || argc == 5;
    const bool d3d11 = measure && wcscmp(argv[1], L"d3d11") == 0;
    const bool d3d11_st = measure && wcscmp(argv[1], L"d3d11-single") == 0;
    const bool d3d12 = measure && wcscmp(argv[1], L"d3d12") == 0;
    const bool d3d12_auto = measure && wcscmp(argv[1], L"d3d12-auto-rate") == 0;
    const bool av1 = measure && wcscmp(argv[3], L"av1") == 0;
    const bool h264 = measure && wcscmp(argv[3], L"h264") == 0;
    const bool second = argc == 5;
    LUID luid{}, second_luid{};
    if (!list && (!(d3d11 || d3d11_st || d3d12 || d3d12_auto) || !(av1 || h264) ||
                  !ParseLuid(argv[2], luid) ||
                  (second && (!(d3d12 || d3d12_auto) || !ParseLuid(argv[4], second_luid) ||
                              (luid.HighPart == second_luid.HighPart && luid.LowPart == second_luid.LowPart))))) {
        std::fprintf(stderr, "Usage: d3d_decode_overhead list\n"
                             "       d3d_decode_overhead d3d11|d3d11-single HIGH:LOW av1|h264\n"
                             "       d3d_decode_overhead d3d12|d3d12-auto-rate HIGH:LOW av1|h264 [SECOND_HIGH:LOW]\n");
        return EXIT_FAILURE;
    }

    if (!list) {
        Check(GetModuleHandleW(L"dxgi.dll") || GetModuleHandleW(L"d3d11.dll") ||
              GetModuleHandleW(L"d3d12.dll") ? E_UNEXPECTED : S_OK, "Preloaded graphics API DLL");
        std::puts("milestone,private_ws_bytes,private_commit_bytes");
        Sample("baseline");
    }

    const SystemLibrary dxgi(L"dxgi.dll");
    const auto create_factory = dxgi.Proc<decltype(&CreateDXGIFactory2)>("CreateDXGIFactory2");
    ComPtr<IDXGIFactory4> factory;
    Check(create_factory(0, IID_PPV_ARGS(&factory)), "CreateDXGIFactory2");
    if (list) {
        ListAdapters(factory.Get());
        return EXIT_SUCCESS;
    }

    const auto adapter = SelectAdapter(factory.Get(), luid);
    const auto second_adapter = second ? SelectAdapter(factory.Get(), second_luid) : ComPtr<IDXGIAdapter1>{};
    Sample("dxgi_adapter");

    if (d3d11 || d3d11_st) {
        MeasureD3D11(adapter.Get(), av1, d3d11_st);
    } else {
        MeasureD3D12(adapter.Get(), second_adapter.Get(), av1, d3d12_auto);
    }
    return EXIT_SUCCESS;
}
