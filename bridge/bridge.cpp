#include <juce_audio_processors/juce_audio_processors.h>
#include <juce_gui_extra/juce_gui_extra.h>
#include <memory>
#include <cstring>
#include <X11/Xlib.h>

namespace {
struct HostApplication : juce::JUCEApplication {
    const juce::String getApplicationName() override {return "OPS7 x8";}
    const juce::String getApplicationVersion() override {return "0.1.0";}
    void initialise(const juce::String&) override {}
    void shutdown() override {}
};
std::unique_ptr<juce::JUCEApplicationBase> hostApplication;
thread_local std::string error;

struct EditorWindow : juce::DocumentWindow {
    EditorWindow(juce::AudioProcessorEditor* ed, int slot) : DocumentWindow("OPS7 / " + juce::String(slot), juce::Colour(0xff161c24), closeButton) {
        setUsingNativeTitleBar(true); setContentOwned(ed, true); setResizable(ed->isResizable(), false); centreWithSize(getWidth(), getHeight()); setVisible(true);
    }
    void closeButtonPressed() override { setVisible(false); }
};
struct Clock : juce::AudioPlayHead {
    int64_t samples=0; double rate=48000;
    juce::Optional<PositionInfo> getPosition() const override { PositionInfo p; p.setTimeInSamples(samples); p.setTimeInSeconds(samples/rate); p.setBpm(120); p.setPpqPosition(samples/rate*2); p.setIsPlaying(true); return p; }
};
struct Plugin {
    std::unique_ptr<juce::AudioPluginInstance> p;
    std::unique_ptr<EditorWindow> window;
    juce::AudioBuffer<float> buffer;
    juce::MidiBuffer midi;
    Clock clock;
    int capacity=8192;
    ~Plugin() { window.reset(); if(p) { p->releaseResources(); p->setPlayHead(nullptr); } }
};
}
extern "C" {
struct MidiEvent { int offset; int size; unsigned char bytes[16]; };
const char* ops_error() { return error.c_str(); }
static XErrorHandler previousXHandler = nullptr;
static int hostXError(Display* d, XErrorEvent* e) {
    // OPS7 probes an unset parent window before its view is attached.
    if(e->error_code == BadWindow && e->resourceid == 0 && e->request_code == 20) return 0;
    return previousXHandler ? previousXHandler(d,e) : 0;
}
void ops_init() {
    XInitThreads();
    juce::JUCEApplicationBase::createInstance=[]()->juce::JUCEApplicationBase*{return new HostApplication();};
    hostApplication.reset(juce::JUCEApplicationBase::createInstance());
    juce::initialiseJuce_GUI(); previousXHandler=XSetErrorHandler(hostXError);
}
void ops_pump() { juce::MessageManager::getInstance()->runDispatchLoopUntil(1); }
void ops_shutdown() { hostApplication.reset(); juce::shutdownJuce_GUI(); juce::JUCEApplicationBase::createInstance=nullptr; }
void* ops_create(const char* path, double rate, int block) {
    try {
        juce::VST3PluginFormat format;
        juce::OwnedArray<juce::PluginDescription> descriptions;
        format.findAllTypesForFile(descriptions, path);
        if(descriptions.isEmpty()) { error="No VST3 class found"; return nullptr; }
        juce::String message;
        auto p = format.createInstanceFromDescription(*descriptions[0], rate, block, message);
        if(!p) { error=message.toStdString(); return nullptr; }
        auto h=std::make_unique<Plugin>(); h->p=std::move(p);
        h->p->enableAllBuses();
        h->p->setRateAndBufferSizeDetails(rate, block);
        h->p->prepareToPlay(rate, block);
        h->clock.rate=rate; h->p->setPlayHead(&h->clock);
        h->buffer.setSize(std::max(2, std::max(h->p->getTotalNumInputChannels(), h->p->getTotalNumOutputChannels())), h->capacity);
        h->midi.ensureSize(65536);
        return h.release();
    } catch(const std::exception& e) { error=e.what(); return nullptr; } catch(...) {error="VST3 create failed"; return nullptr;}
}
void ops_destroy(void* ptr) { try { delete static_cast<Plugin*>(ptr); } catch(...) {} }
int ops_process(void* ptr, float* l, float* r, int n, const MidiEvent* events, int count) {
    try {
        auto& h=*static_cast<Plugin*>(ptr);
        if(n>h.capacity) return 0;
        h.buffer.setSize(h.buffer.getNumChannels(), n, false, false, true); h.buffer.clear(); h.midi.clear();
        for(int i=0;i<count;++i) h.midi.addEvent(events[i].bytes, events[i].size, juce::jlimit(0,n-1,events[i].offset));
        h.p->processBlock(h.buffer,h.midi); h.clock.samples+=n;
        std::memcpy(l,h.buffer.getReadPointer(0),n*sizeof(float));
        std::memcpy(r,h.buffer.getReadPointer(std::min(1,h.buffer.getNumChannels()-1)),n*sizeof(float));
        return 1;
    } catch(...) {error="VST3 process failed"; return 0;}
}
int ops_params(void* ptr) { return static_cast<Plugin*>(ptr)->p->getParameters().size(); }
int ops_param_info(void* ptr,int index,char* name,int len,float* value,char* display,int dlen) {
    try { auto* p=static_cast<Plugin*>(ptr)->p->getParameters()[index];
        p->getName(256).copyToUTF8(name,len); *value=p->getValue(); p->getText(*value,128).copyToUTF8(display,dlen); return 1;
    } catch(...) { return 0; }
}
float ops_param_parse(void* ptr,int index,const char* text) { return static_cast<Plugin*>(ptr)->p->getParameters()[index]->getValueForText(text); }
int ops_param_set(void* ptr,int index,float value) {
    try { auto* p=static_cast<Plugin*>(ptr)->p->getParameters()[index]; p->beginChangeGesture(); p->setValueNotifyingHost(value); p->endChangeGesture(); return 1; } catch(...) {return 0;}
}
int ops_state(void* ptr,void** data,size_t* size) {
    try { juce::MemoryBlock b; static_cast<Plugin*>(ptr)->p->getStateInformation(b); *size=b.getSize(); *data=std::malloc(*size); if(!*data) return 0; std::memcpy(*data,b.getData(),*size); return 1; } catch(...) {return 0;}
}
void ops_free(void* ptr) { std::free(ptr); }
int ops_restore(void* ptr,const void* data,int size) { try {auto& h=*static_cast<Plugin*>(ptr); h.p->releaseResources(); h.p->setStateInformation(data,size); h.p->prepareToPlay(h.clock.rate,h.capacity); return 1;} catch(...) {return 0;} }
int ops_latency(void* ptr) { return static_cast<Plugin*>(ptr)->p->getLatencySamples(); }
int ops_editor(void* ptr,int slot) {
    try { auto& h=*static_cast<Plugin*>(ptr); if(h.window) {h.window->setVisible(true); h.window->toFront(true); return 1;}
        auto* ed=h.p->createEditorIfNeeded(); if(!ed) {error="OPS7 editor unavailable"; return 0;} h.window=std::make_unique<EditorWindow>(ed,slot); return 1;
    } catch(...) {error="Editor creation failed"; return 0;}
}
}
