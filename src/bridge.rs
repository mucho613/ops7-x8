use std::{
    ffi::{c_char, c_void, CStr, CString},
    ptr::NonNull,
};
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MidiEvent {
    pub offset: i32,
    pub size: i32,
    pub bytes: [u8; 16],
}
impl MidiEvent {
    pub fn new(bytes: &[u8]) -> Self {
        let mut e = Self::default();
        e.size = bytes.len().min(16) as i32;
        e.bytes[..e.size as usize].copy_from_slice(&bytes[..e.size as usize]);
        e
    }
}
extern "C" {
    fn ops_init();
    fn ops_pump();
    fn ops_shutdown();
    fn ops_error() -> *const c_char;
    fn ops_create(path: *const c_char, rate: f64, block: i32) -> *mut c_void;
    fn ops_destroy(p: *mut c_void);
    fn ops_process(
        p: *mut c_void,
        l: *mut f32,
        r: *mut f32,
        n: i32,
        events: *const MidiEvent,
        count: i32,
    ) -> i32;
    fn ops_params(p: *mut c_void) -> i32;
    fn ops_param_info(
        p: *mut c_void,
        index: i32,
        name: *mut c_char,
        len: i32,
        value: *mut f32,
        display: *mut c_char,
        dlen: i32,
    ) -> i32;
    fn ops_param_set(p: *mut c_void, index: i32, value: f32) -> i32;
    fn ops_state(p: *mut c_void, data: *mut *mut c_void, size: *mut usize) -> i32;
    fn ops_free(p: *mut c_void);
    fn ops_restore(p: *mut c_void, data: *const c_void, size: i32) -> i32;
    fn ops_latency(p: *mut c_void) -> i32;
    fn ops_editor(p: *mut c_void, slot: i32) -> i32;
}
pub fn init() {
    unsafe { ops_init() }
}
pub fn pump() {
    unsafe { ops_pump() }
}
pub fn shutdown() {
    unsafe { ops_shutdown() }
}
fn error() -> String {
    unsafe { CStr::from_ptr(ops_error()).to_string_lossy().into_owned() }
}
pub struct Plugin(NonNull<c_void>);
// Ownership crosses to the audio thread only under the rack's exclusive lock.
// Construction, state changes, editors and destruction stay on the main thread.
unsafe impl Send for Plugin {}
impl Plugin {
    pub fn tune(&mut self, cents: f32) -> Result<(), String> {
        let state = self.state()?;
        let tuned = crate::tuning::retune(&state, cents)?;
        self.restore(&tuned)
    }
    pub fn new(path: &str, rate: f64, block: usize) -> Result<Self, String> {
        let path = CString::new(path).map_err(|e| e.to_string())?;
        NonNull::new(unsafe { ops_create(path.as_ptr(), rate, block as i32) })
            .map(Self)
            .ok_or_else(error)
    }
    pub fn process(
        &mut self,
        l: &mut [f32],
        r: &mut [f32],
        events: &[MidiEvent],
    ) -> Result<(), String> {
        assert_eq!(l.len(), r.len());
        if unsafe {
            ops_process(
                self.0.as_ptr(),
                l.as_mut_ptr(),
                r.as_mut_ptr(),
                l.len() as i32,
                events.as_ptr(),
                events.len() as i32,
            )
        } == 0
        {
            Err("OPS7 processing failed".into())
        } else {
            Ok(())
        }
    }
    pub fn params(&self) -> Vec<(i32, String, f32, String)> {
        (0..unsafe { ops_params(self.0.as_ptr()) })
            .map(|i| {
                let mut n = [0i8; 512];
                let mut d = [0i8; 512];
                let mut v = 0.;
                unsafe {
                    ops_param_info(
                        self.0.as_ptr(),
                        i,
                        n.as_mut_ptr(),
                        512,
                        &mut v,
                        d.as_mut_ptr(),
                        512,
                    );
                    (
                        i,
                        CStr::from_ptr(n.as_ptr()).to_string_lossy().into_owned(),
                        v,
                        CStr::from_ptr(d.as_ptr()).to_string_lossy().into_owned(),
                    )
                }
            })
            .collect()
    }
    pub fn set(&mut self, i: i32, v: f32) {
        unsafe {
            ops_param_set(self.0.as_ptr(), i, v.clamp(0., 1.));
        }
    }
    pub fn state(&self) -> Result<Vec<u8>, String> {
        let mut p = std::ptr::null_mut();
        let mut n = 0;
        if unsafe { ops_state(self.0.as_ptr(), &mut p, &mut n) } == 0 {
            return Err("Cannot capture OPS7 state".into());
        }
        let b = unsafe { std::slice::from_raw_parts(p.cast::<u8>(), n).to_vec() };
        unsafe { ops_free(p) };
        Ok(b)
    }
    pub fn restore(&mut self, b: &[u8]) -> Result<(), String> {
        // JUCE silently ignores malformed states; reject them before calling it.
        crate::tuning::retune(b, 0.)?;
        if b.len() > i32::MAX as usize {
            return Err("State too large".into());
        }
        if unsafe { ops_restore(self.0.as_ptr(), b.as_ptr().cast(), b.len() as i32) } == 0 {
            Err("Cannot restore OPS7 state".into())
        } else {
            Ok(())
        }
    }
    pub fn latency(&self) -> usize {
        unsafe { ops_latency(self.0.as_ptr()).max(0) as usize }
    }
    pub fn editor(&mut self, slot: usize) -> Result<(), String> {
        if unsafe { ops_editor(self.0.as_ptr(), slot as i32) } == 0 {
            Err(error())
        } else {
            Ok(())
        }
    }
}
impl Drop for Plugin {
    fn drop(&mut self) {
        unsafe { ops_destroy(self.0.as_ptr()) }
    }
}
