// Included by nx_capture.cpp. WGC and video processor share the capture device.
// The scaled NV12 surface is read back once for the asynchronous hardware MFT.
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <codecapi.h>
#include <wmcodecdsp.h>
#include <algorithm>
#include <vector>
#pragma comment(lib,"mfplat")
#pragma comment(lib,"mfuuid")
#pragma comment(lib,"oleaut32")
#pragma comment(lib,"strmiids")

namespace nx {
struct Startup {
    Startup() { check_hresult(MFStartup(MF_VERSION)); }
    ~Startup() { MFShutdown(); }
};
struct Activations {
    IMFActivate** list{};
    UINT32 count{};
    ~Activations() {
        for (UINT32 i=0;i<count;i++) list[i]->Release();
        CoTaskMemFree(list);
    }
};
// One callback per outstanding MFT request. It owns no Codec references:
// a late completion after a timeout cannot access the released encoder.
struct EventReady : implements<EventReady, IMFAsyncCallback> {
    handle ready{CreateEventW(nullptr, FALSE, FALSE, nullptr)};
    com_ptr<IMFMediaEventGenerator> source;
    com_ptr<IMFMediaEvent> event;
    HRESULT status = E_FAIL;
    HRESULT __stdcall GetParameters(DWORD*, DWORD*) noexcept override { return E_NOTIMPL; }
    HRESULT __stdcall Invoke(IMFAsyncResult* value) noexcept override {
        status = source->EndGetEvent(value,event.put());
        source = nullptr;
        SetEvent(ready.get());
        return S_OK;
    }
};
struct Codec {
    Startup mf;
    com_ptr<IMFTransform> mft;
    com_ptr<IMFMediaEventGenerator> events;
    com_ptr<ICodecAPI> api;
    com_ptr<ID3D11VideoDevice> vd;
    com_ptr<ID3D11VideoContext> vc;
    com_ptr<ID3D11VideoProcessorEnumerator> formats;
    com_ptr<ID3D11VideoProcessor> processor;
    com_ptr<ID3D11VideoProcessorOutputView> view;
    com_ptr<ID3D11Texture2D> nv12, staging;
    wchar_t name[256]{};
    UINT width,height;
    RECT content{};
    LONGLONG index{};
    bool need=false, have=false;
    int64_t last_ticks{};


    void option(const GUID& id, ULONG number, bool boolean=false) {
        VARIANT v{};
        if (boolean) { v.vt=VT_BOOL; v.boolVal=VARIANT_TRUE; }
        else { v.vt=VT_UI4; v.ulVal=number; }
        check_hresult(api->SetValue(&id,&v));
    }
    com_ptr<IMFMediaType> type(bool output) {
        com_ptr<IMFMediaType> t;
        check_hresult(MFCreateMediaType(t.put()));
        check_hresult(t->SetGUID(MF_MT_MAJOR_TYPE,MFMediaType_Video));
        check_hresult(t->SetGUID(MF_MT_SUBTYPE,output?MFVideoFormat_H264:MFVideoFormat_NV12));
        check_hresult(MFSetAttributeSize(t.get(),MF_MT_FRAME_SIZE,width,height));
        check_hresult(MFSetAttributeRatio(t.get(),MF_MT_FRAME_RATE,30,1));
        check_hresult(MFSetAttributeRatio(t.get(),MF_MT_PIXEL_ASPECT_RATIO,1,1));
        check_hresult(t->SetUINT32(MF_MT_INTERLACE_MODE,MFVideoInterlace_Progressive));
        t->SetUINT32(MF_MT_YUV_MATRIX,MFVideoTransferMatrix_BT709);
        t->SetUINT32(MF_MT_VIDEO_NOMINAL_RANGE,MFNominalRange_16_235);
        if (output) {
            check_hresult(t->SetUINT32(MF_MT_AVG_BITRATE,width==1056?2500000:4000000));
            check_hresult(t->SetUINT32(MF_MT_MPEG2_PROFILE,eAVEncH264VProfile_Base));
        }
        return t;
    }
    void init(Capture* c, UINT w, UINT h) {
        width=w; height=h;
        MFT_REGISTER_TYPE_INFO output{MFMediaType_Video,MFVideoFormat_H264};
        Activations a;
        check_hresult(MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE|MFT_ENUM_FLAG_SORTANDFILTER,nullptr,&output,&a.list,&a.count));
        for(UINT32 i=0;i<a.count;i++){
            if(SUCCEEDED(a.list[i]->ActivateObject(__uuidof(IMFTransform),mft.put_void()))) {
                a.list[i]->GetString(MFT_FRIENDLY_NAME_Attribute,name,256,nullptr);
                break;
            }
            mft=nullptr;
        }
        if(!mft) throw hresult_error(E_NOINTERFACE);
        events=mft.as<IMFMediaEventGenerator>();
        api=mft.as<ICodecAPI>();
        com_ptr<IMFAttributes> attr;
        check_hresult(mft->GetAttributes(attr.put()));
        check_hresult(attr->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK,TRUE));
        attr->SetUINT32(MF_LOW_LATENCY,TRUE);
        option(CODECAPI_AVLowLatencyMode,1,true);
        option(CODECAPI_AVEncMPVDefaultBPictureCount,0);
        option(CODECAPI_AVEncCommonRateControlMode,eAVEncCommonRateControlMode_CBR);
        option(CODECAPI_AVEncCommonMeanBitRate,w==1056?2500000:4000000);
        check_hresult(mft->SetOutputType(0,type(true).get(),0));
        check_hresult(mft->SetInputType(0,type(false).get(),0));
        check_hresult(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,0));
        check_hresult(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM,0));

        vd=c->device.as<ID3D11VideoDevice>();
        vc=c->context.as<ID3D11VideoContext>();
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC desc{};
        desc.InputFrameFormat=D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
        desc.InputFrameRate=desc.OutputFrameRate={30,1};
        desc.InputWidth=c->width; desc.InputHeight=c->height;
        desc.OutputWidth=w; desc.OutputHeight=h;
        desc.Usage=D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
        check_hresult(vd->CreateVideoProcessorEnumerator(&desc,formats.put()));
        check_hresult(vd->CreateVideoProcessor(formats.get(),0,processor.put()));
        D3D11_TEXTURE2D_DESC d{};
        d.Width=w; d.Height=h; d.MipLevels=d.ArraySize=d.SampleDesc.Count=1;
        d.Format=DXGI_FORMAT_NV12; d.BindFlags=D3D11_BIND_RENDER_TARGET;
        check_hresult(c->device->CreateTexture2D(&d,nullptr,nv12.put()));
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC od{};
        od.ViewDimension=D3D11_VPOV_DIMENSION_TEXTURE2D;
        check_hresult(vd->CreateVideoProcessorOutputView(nv12.get(),formats.get(),&od,view.put()));
        d.BindFlags=0; d.Usage=D3D11_USAGE_STAGING; d.CPUAccessFlags=D3D11_CPU_ACCESS_READ;
        check_hresult(c->device->CreateTexture2D(&d,nullptr,staging.put()));
        const double scale=(std::min)(double(w)/c->width,double(h)/c->height);
        const LONG x=LONG(c->width*scale+.5),y=LONG(c->height*scale+.5);
        content.left=((w-x)/2)&~1; content.top=((h-y)/2)&~1;
        content.right=content.left+x; content.bottom=content.top+y;
        RECT padded=content,src{0,0,c->width,c->height};
        padded.right+=x&1; padded.bottom+=y&1;
        vc->VideoProcessorSetStreamSourceRect(processor.get(),0,TRUE,&src);
        vc->VideoProcessorSetStreamDestRect(processor.get(),0,TRUE,&padded);
        vc->VideoProcessorSetStreamFrameFormat(processor.get(),0,D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        vc->VideoProcessorSetStreamAutoProcessingMode(processor.get(),0,FALSE);
        D3D11_VIDEO_PROCESSOR_COLOR_SPACE color{};
        color.YCbCr_Matrix=1; color.Nominal_Range=1;
        vc->VideoProcessorSetStreamColorSpace(processor.get(),0,&color);
        color.Nominal_Range=2;
        vc->VideoProcessorSetOutputColorSpace(processor.get(),&color);
        D3D11_VIDEO_COLOR black{}; black.RGBA.A=1;
        vc->VideoProcessorSetOutputBackgroundColor(processor.get(),FALSE,&black);
    }
    ~Codec() {
        if(mft) {
            mft->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH,0);
            mft->ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING,0);
            if(auto stop=mft.try_as<IMFShutdown>()) stop->Shutdown();
        }
    }
    void wait(bool& flag) {
        auto end=GetTickCount64()+650;
        while(!flag) {
            if(GetTickCount64()>end) throw hresult_error(E_ABORT);
            com_ptr<IMFMediaEvent> e;
            auto completion = make_self<EventReady>();
            if (!completion->ready) throw_last_error();
            completion->source = events;
            check_hresult(events->BeginGetEvent(completion.get(), nullptr));
            const auto now = GetTickCount64();
            if (now >= end || WaitForSingleObject(completion->ready.get(), DWORD(end-now)) != WAIT_OBJECT_0)
                throw hresult_error(E_ABORT);
            check_hresult(completion->status);
            e = std::move(completion->event);
            HRESULT hr{};
            MediaEventType kind;
            check_hresult(e->GetType(&kind));
            check_hresult(e->GetStatus(&hr)); check_hresult(hr);
            if(kind==METransformNeedInput) need=true;
            if(kind==METransformHaveOutput) have=true;
        }
        flag=false;
    }
    void convert(Capture* c,ID3D11Texture2D* source,int64_t ticks) {
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC desc{};
        desc.ViewDimension=D3D11_VPIV_DIMENSION_TEXTURE2D;
        com_ptr<ID3D11VideoProcessorInputView> input;
        check_hresult(vd->CreateVideoProcessorInputView(source,formats.get(),&desc,input.put()));
        D3D11_VIDEO_PROCESSOR_STREAM stream{};
        stream.Enable=TRUE; stream.pInputSurface=input.get();
        check_hresult(vc->VideoProcessorBlt(processor.get(),view.get(),UINT(index),1,&stream));
        c->context->CopyResource(staging.get(),nv12.get());
        last_ticks=ticks;
    }
    int encode(Capture* c, bool key, BYTE* output, DWORD capacity, int64_t* us) {
        com_ptr<IMFSample> sample;
        com_ptr<IMFMediaBuffer> buffer;
        DWORD length=width*height*3/2;
        check_hresult(MFCreateSample(sample.put()));
        check_hresult(MFCreateMemoryBuffer(length,buffer.put()));
        BYTE* dest;
        check_hresult(buffer->Lock(&dest,nullptr,nullptr));
        D3D11_MAPPED_SUBRESOURCE map{};
        HRESULT hr=c->context->Map(staging.get(),0,D3D11_MAP_READ,0,&map);
        if(SUCCEEDED(hr)){
            for(UINT i=0;i<height*3/2;i++)
                memcpy(dest+i*width,static_cast<BYTE*>(map.pData)+i*map.RowPitch,width);
            c->context->Unmap(staging.get(),0);
        }
        buffer->Unlock(); check_hresult(hr);
        check_hresult(buffer->SetCurrentLength(length));
        check_hresult(sample->AddBuffer(buffer.get()));
        const LONGLONG pts = index*10000000/30;
        check_hresult(sample->SetSampleTime(pts));
        sample->SetSampleDuration(10000000/30);
        wait(need);
        if(index && (key || index%90==0)) option(CODECAPI_AVEncVideoForceKeyFrame,1);
        LARGE_INTEGER start,end,freq;
        QueryPerformanceFrequency(&freq); QueryPerformanceCounter(&start);
        check_hresult(mft->ProcessInput(0,sample.get(),0));
        index++;
        wait(have);
        for(int attempt=0;attempt<3;attempt++){
            MFT_OUTPUT_DATA_BUFFER out{};
            DWORD status{};
            hr=mft->ProcessOutput(0,1,&out,&status);
            if(out.pEvents) out.pEvents->Release();
            com_ptr<IMFSample> coded;
            coded.attach(out.pSample);
            if(hr==MF_E_TRANSFORM_STREAM_CHANGE){
                com_ptr<IMFMediaType> t;
                check_hresult(mft->GetOutputAvailableType(0,0,t.put()));
                check_hresult(mft->SetOutputType(0,t.get(),0));
                wait(have);
                continue;
            }
            if(hr==MF_E_TRANSFORM_NEED_MORE_INPUT){ wait(have); continue; }
            check_hresult(hr);
            if(!coded) throw hresult_error(E_FAIL);
            LONGLONG actual{};
            check_hresult(coded->GetSampleTime(&actual));
            if(actual != pts) throw hresult_error(E_FAIL);
            QueryPerformanceCounter(&end);
            *us=(end.QuadPart-start.QuadPart)*1000000/freq.QuadPart;
            buffer=nullptr;
            check_hresult(coded->ConvertToContiguousBuffer(buffer.put()));
            check_hresult(buffer->Lock(&dest,nullptr,&length));
            if(length<=capacity) memcpy(output,dest,length);
            buffer->Unlock();
            if(!length || length>capacity) throw hresult_error(E_FAIL);
            return int(length);
        }
        throw hresult_error(E_FAIL);
    }
};
}
API nx::Codec* h264_open(Capture* c, int w,int h, RECT* rect, HRESULT* error) {
    try {
        auto codec=std::make_unique<nx::Codec>();
        codec->init(c,w,h);
        *rect=codec->content;
        return codec.release();
    } catch (...) { *error=to_hresult(); return nullptr; }
}
// WSS may skip a retained texture. The legacy export (also used by RTC)
// still encodes at the caller's cadence and never reports an idle result.
API int h264_read_wss(Capture* c,nx::Codec* codec,BYTE* buffer,int capacity,int key,int64_t* us,
                      int repeat,int* idle) {
    *idle=0;
    try {
        if(*c->closed) return -1;
        Direct3D11CaptureFrame frame{nullptr};
        int64_t ticks=0;
        if(take_latest_frame(c,frame,ticks)){
            auto size=frame.ContentSize();
            if(size.Width!=c->width || size.Height!=c->height) return -1;
            auto access=frame.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
            com_ptr<ID3D11Texture2D> texture;
            check_hresult(access->GetInterface(__uuidof(ID3D11Texture2D),texture.put_void()));
            codec->convert(c,texture.get(),ticks);
        } else if(!codec->index) return 0;
        else if(c->fence_ticks>0 && codec->last_ticks<=c->fence_ticks) return 0;
        else if(!key && !repeat){
            *idle=1;
            return 0;
        }
        return codec->encode(c,key!=0,buffer,capacity,us);
    } catch (...) { return int(to_hresult()); }
}
API int h264_read(Capture* c,nx::Codec* codec,BYTE* buffer,int capacity,int key,int64_t* us) {
    int idle;
    return h264_read_wss(c,codec,buffer,capacity,key,us,1,&idle);
}
API const wchar_t* h264_name(nx::Codec* codec) { return codec->name; }
API int64_t h264_last_ticks(nx::Codec* codec) { return codec ? codec->last_ticks : 0; }
API void h264_close(nx::Codec* codec) { delete codec; }
