// One owner (the frames thread) per capture. No desktop fallback.
#include <windows.h>
#include <dwmapi.h>
#pragma comment(lib, "dwmapi.lib")
#include <roapi.h>
#include <d3d11.h>
#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
#include <memory>
#include <atomic>
using namespace winrt;
using namespace winrt::Windows::Graphics::Capture;
using namespace winrt::Windows::Graphics::DirectX;
using namespace winrt::Windows::Graphics::DirectX::Direct3D11;

struct CaptureDpi {
    DPI_AWARENESS_CONTEXT previous = SetThreadDpiAwarenessContext(
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    ~CaptureDpi() noexcept {
        if (previous) SetThreadDpiAwarenessContext(previous);
    }
};

struct Capture {
    com_ptr<ID3D11Device> device;
    com_ptr<ID3D11DeviceContext> context;
    com_ptr<ID3D11Texture2D> staging;
    IDirect3DDevice renderer{nullptr};
    GraphicsCaptureItem item{nullptr};
    Direct3D11CaptureFramePool pool{nullptr};
    GraphicsCaptureSession session{nullptr};
    std::shared_ptr<std::atomic_bool> closed = std::make_shared<std::atomic_bool>(false);
    event_token token{};
    int width{}, height{};
    int64_t fence_ticks = 0;
    static constexpr int pool_depth = 2;
    int pending_presentations = 0;
    LONGLONG refresh_deadline = 0;
    bool cursor = true;
    unsigned refresh_count = 0;
    std::shared_ptr<handle> arrived = std::make_shared<handle>(
        CreateEventW(nullptr, FALSE, FALSE, nullptr));
    void watch(Direct3D11CaptureFramePool const& source) {
        if (!*arrived) return;
        // Only the signal is shared with WGC. The capture thread still owns
        // every texture, fence and privacy decision, including late callbacks.
        source.FrameArrived([signal=arrived](auto const&,auto const&) {
            SetEvent(signal->get());
        });
    }
    ~Capture() noexcept {
        try { if (token.value) item.Closed(token); } catch (...) {}
        try { if (session) session.Close(); } catch (...) {}
        try { if (pool) pool.Close(); } catch (...) {}
    }
};

// Return the latest queued frame strictly after the protected timestamp
// fence, discarding older frames without exposing them to the caller.
static bool take_latest_frame(Capture* c, Direct3D11CaptureFrame& out, int64_t& ticks) {
    Direct3D11CaptureFrame latest{nullptr};
    int64_t latest_ticks = 0;
    // Bound time away from authority checks even on a stalled desktop.
    const auto until = GetTickCount64() + 24;
    for (;;) {
        auto next = c->pool.TryGetNextFrame();
        if (!next) {
            if (latest || !c->refresh_deadline || !*c->arrived) break;
            const auto now = GetTickCount64();
            if (now >= until || WaitForSingleObject(c->arrived->get(),DWORD(until-now)) != WAIT_OBJECT_0)
                break;
            continue;
        }
        auto stamp = next.SystemRelativeTime().count();
        // Both pool slots may be in flight when the queue is empty.
        // Advance past each distinct presentation before reusing pixels.
        if (c->pending_presentations && stamp > c->fence_ticks) {
            c->fence_ticks = stamp;
            --c->pending_presentations;
            next.Close();
            continue;
        }
        if (stamp > c->fence_ticks) {
            latest = next;
            latest_ticks = stamp;
        } else {
            next.Close();
        }
    }
    if (!latest && c->refresh_deadline) {
        LARGE_INTEGER qpc{};
        if (QueryPerformanceCounter(&qpc) && qpc.QuadPart >= c->refresh_deadline) {
            // Sparse sources can stop publishing before the fence is crossed.
            // Request an initial surface on an isolated pool once per boundary.
            // Retain the D3D device, capture item and codec, never the old pixels.
            c->refresh_deadline = 0;
            auto pool = Direct3D11CaptureFramePool::CreateFreeThreaded(c->renderer,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,Capture::pool_depth,c->item.Size());
            c->watch(pool);
            auto session = pool.CreateCaptureSession(c->item);
            session.IsCursorCaptureEnabled(c->cursor);
            session.StartCapture();
            c->session.Close();
            c->pool.Close();
            c->pool = std::move(pool);
            c->session = std::move(session);
            c->pending_presentations = 0;
            ++c->refresh_count;
        }
    }
    if (!latest) return false;
    c->refresh_deadline = 0;
    out = latest;
    ticks = latest_ticks;
    return true;
}
#define API extern "C" __declspec(dllexport)
static_assert(sizeof(void*) == 8);
API int abi_version() { return 2; }
// C++/WinRT caches agile factories. Keep the MTA alive across capture
// threads and capability probes, including rapid monitor changes.
static bool keep_mta() {
    static CO_MTA_USAGE_COOKIE cookie{};
    static const HRESULT hr = CoIncrementMTAUsage(&cookie);
    return SUCCEEDED(hr);
}
API int capability() {
    if (!keep_mta()) return 0;
    HRESULT hr = RoInitialize(RO_INIT_MULTITHREADED);
    if (FAILED(hr) && hr != RPC_E_CHANGED_MODE) return 0;
    bool ok = false;
    try { ok = GraphicsCaptureSession::IsSupported(); } catch (...) {}
    if (SUCCEEDED(hr)) RoUninitialize();
    return ok;
}
static Capture* start(HWND hwnd, HMONITOR monitor, bool cursor=true) {
    CaptureDpi dpi;
    if (!dpi.previous || !keep_mta()) return nullptr;
    if (FAILED(RoInitialize(RO_INIT_MULTITHREADED))) return nullptr;
    try {
        auto c = std::make_unique<Capture>();
        check_hresult(D3D11CreateDevice(nullptr,D3D_DRIVER_TYPE_HARDWARE,nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,nullptr,0,D3D11_SDK_VERSION,
            c->device.put(),nullptr,c->context.put()));
        com_ptr<::IInspectable> inspect;
        check_hresult(CreateDirect3D11DeviceFromDXGIDevice(c->device.as<IDXGIDevice>().get(),inspect.put()));
        auto factory = get_activation_factory<GraphicsCaptureItem,IGraphicsCaptureItemInterop>();
        if (monitor)
            check_hresult(factory->CreateForMonitor(monitor,guid_of<GraphicsCaptureItem>(),put_abi(c->item)));
        else
            check_hresult(factory->CreateForWindow(hwnd,guid_of<GraphicsCaptureItem>(),put_abi(c->item)));
        c->token = c->item.Closed([flag=c->closed](auto const&,auto const&) { flag->store(true); });
        auto size = c->item.Size();
        c->width=size.Width; c->height=size.Height;
        c->renderer = inspect.as<IDirect3DDevice>();
        c->pool = Direct3D11CaptureFramePool::CreateFreeThreaded(c->renderer,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,Capture::pool_depth,size);
        c->watch(c->pool);
        c->session=c->pool.CreateCaptureSession(c->item);
        c->cursor = cursor;
        c->session.IsCursorCaptureEnabled(cursor);
        c->session.StartCapture();
        return c.release();
    } catch (...) { RoUninitialize(); return nullptr; }
}
API Capture* open(HWND hwnd) { return start(hwnd,nullptr); }
API Capture* open_monitor(HMONITOR monitor) { return start(nullptr,monitor); }
// Optional extension: preserve the original exports for peers without an overlay.
API Capture* open_without_cursor(void* target, int monitor) {
    return monitor ? start(nullptr,static_cast<HMONITOR>(target),false)
                   : start(static_cast<HWND>(target),nullptr,false);
}
// 0 = no new surface or resizing, -1 = stop and discard.
API int read_latest(Capture* c, BYTE* buffer, size_t bytes, int* w, int* h, int64_t* ticks) {
    CaptureDpi dpi;
    if (!dpi.previous) return -1;
    try {
        if (*c->closed || FAILED(c->device->GetDeviceRemovedReason())) return -1;
        Direct3D11CaptureFrame frame{nullptr};
        int64_t frame_ticks = 0;
        if (!take_latest_frame(c, frame, frame_ticks)) return 0;
        auto size = frame.ContentSize();
        *w=size.Width; *h=size.Height;
        if (*w<=0 || *h<=0) return 0;
        if (size_t(*w)*4*(*h)>bytes) return -1;
        if (*w!=c->width || *h!=c->height) {
            frame.Close();
            frame = nullptr;
            c->staging = nullptr;
            c->pool.Recreate(c->renderer, DirectXPixelFormat::B8G8R8A8UIntNormalized,Capture::pool_depth,size);
            c->width=*w; c->height=*h;
            return 0;
        }
        *ticks=frame_ticks;
        auto access=frame.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
        com_ptr<ID3D11Texture2D> texture;
        check_hresult(access->GetInterface(__uuidof(ID3D11Texture2D),texture.put_void()));
        D3D11_TEXTURE2D_DESC desc{};
        texture->GetDesc(&desc);
        if (desc.Width<UINT(*w) || desc.Height<UINT(*h)) return -1;
        if (!c->staging) {
            desc.Usage=D3D11_USAGE_STAGING; desc.BindFlags=0; desc.MiscFlags=0;
            desc.CPUAccessFlags=D3D11_CPU_ACCESS_READ;
            check_hresult(c->device->CreateTexture2D(&desc,nullptr,c->staging.put()));
        }
        c->context->CopyResource(c->staging.get(),texture.get());
        D3D11_MAPPED_SUBRESOURCE map{};
        check_hresult(c->context->Map(c->staging.get(),0,D3D11_MAP_READ,0,&map));
        for(int y=0;y<*h;++y)
            memcpy(buffer+size_t(y)*(*w)*4,static_cast<BYTE*>(map.pData)+size_t(y)*map.RowPitch,*w*4);
        c->context->Unmap(c->staging.get(),0);
        return *c->closed ? -1 : 1;
    } catch (...) { return -1; }
}
// Optional ABI 2 extension. Older DLLs do not export this and callers must
// fall back to reopening capture/encoder instead of reusing media.
API int capture_set_fence(Capture* c, int64_t ticks) {
    if (!c) return -1;
    // Wait for the compositor to present the newly authorized foreground
    // before sampling QPC. A pre-switch surface can carry a future timestamp.
    if (FAILED(DwmFlush())) return -1;
    LARGE_INTEGER qpc{}, freq{};
    if (ticks <= 0 || !QueryPerformanceFrequency(&freq) || !QueryPerformanceCounter(&qpc)) return -1;
    const auto hz = freq.QuadPart;
    const auto now = qpc.QuadPart/hz*10000000 + qpc.QuadPart%hz*10000000/hz;
    // Fence at application time too, even if the caller clock has a different origin.
    if (ticks > now || now-ticks > 50000000) return -1;
    // A queued surface can already carry the next DWM presentation time.
    // Discard it even if its timestamp is ahead of this QPC reading.
    try {
        for (int n=0; n<8; ++n) {
            auto old = c->pool.TryGetNextFrame();
            if (!old) {
                c->fence_ticks = now;
                c->pending_presentations = Capture::pool_depth;
                DWM_TIMING_INFO timing{};
                timing.cbSize = sizeof(timing);
                c->refresh_deadline = 0;
                if (SUCCEEDED(DwmGetCompositionTimingInfo(nullptr,&timing)) && timing.qpcRefreshPeriod)
                    c->refresh_deadline = qpc.QuadPart + 7*timing.qpcRefreshPeriod;
                return 0;
            }
            old.Close();
        }
    } catch (...) { return -1; }
    return -1;
}
API unsigned capture_refresh_count(Capture* c) { return c ? c->refresh_count : 0; }
API void close(Capture* c) { CaptureDpi dpi; delete c; RoUninitialize(); }

#include "nx_h264.cpp"
