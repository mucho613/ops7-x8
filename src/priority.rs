//! Priority is acquired only at live-audio startup, never for offline renders.
use audio_thread_priority::{
    demote_current_thread_from_real_time, promote_current_thread_to_real_time, RtPriorityHandle,
};
use std::cell::RefCell;
struct Priority(Option<RtPriorityHandle>);
impl Drop for Priority {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            let _ = demote_current_thread_from_real_time(h);
        }
    }
}
thread_local! {static PRIORITY:RefCell<Priority>=const{RefCell::new(Priority(None))};}
pub fn enable(frames: u32, rate: u32) -> bool {
    PRIORITY.with(|p| {
        let mut p = p.borrow_mut();
        if p.0.is_some() {
            return true;
        }
        match // The RTKit CPU budget must cover the maximum supported render block,
        // not one short ALSA period (Rayon may spin briefly before parking).
        promote_current_thread_to_real_time(frames.max(crate::engine::BLOCK as u32), rate) {
            Ok(h) => {
                p.0 = Some(h);
                true
            }
            Err(e) => {
                eprintln!("OPS7 x8: RTKit priority unavailable: {e}");
                false
            }
        }
    })
}
pub fn disable() {
    PRIORITY.with(|p| {
        if let Some(h) = p.borrow_mut().0.take() {
            let _ = demote_current_thread_from_real_time(h);
        }
    });
}
