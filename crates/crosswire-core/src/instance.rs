//! One running copy of the app per signed-in user. A named event stands for the running copy: whoever creates it is the
//! first, and a later one sets it to ask the first to show its window.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

/// `Local\`: per sign-in session, so two people signed in to one PC can each run the app.
const NAME: PCWSTR = w!("Local\\KeyErrorFinn.Crosswire.Show");

pub enum Instance {
    First(First),
    Another(Another),
    /// Windows would not say; better to start than not.
    Unknown,
}

struct Event(HANDLE);

// SAFETY: a kernel handle can be used from any thread.
unsafe impl Send for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateEventW.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// This is the only copy, for as long as this value (or the thread of [`First::on_show_request`]) lives.
pub struct First(Event);

/// Another copy is running.
pub struct Another(Event);

/// Find out whether the app runs already, and claim the place if not.
pub fn claim() -> Instance {
    claim_as(NAME)
}

fn claim_as(name: PCWSTR) -> Instance {
    // SAFETY: plain call; the last error is read before anything else can change it.
    unsafe {
        match CreateEventW(None, false, false, name) {
            Ok(h) if GetLastError() == ERROR_ALREADY_EXISTS => Instance::Another(Another(Event(h))),
            Ok(h) => Instance::First(First(Event(h))),
            Err(_) => Instance::Unknown,
        }
    }
}

impl First {
    /// Call `show` whenever another copy was started.
    pub fn on_show_request(self, show: impl Fn() + Send + 'static) {
        let thread = std::thread::Builder::new().name("show-request".into());
        let _ = thread.spawn(move || {
            let event = self.0;
            // SAFETY: the handle lives as long as this thread.
            while unsafe { WaitForSingleObject(event.0, INFINITE) } == WAIT_OBJECT_0 {
                show();
            }
        });
    }
}

impl Another {
    /// Ask the running copy to show its window.
    pub fn show(&self) {
        // SAFETY: valid handle. The user just started this copy, so it may pass on the right to come to the front.
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetEvent(self.0 .0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_second_copy_asks_the_first_to_show_itself() {
        let name = w!("Local\\KeyErrorFinn.Crosswire.InstanceTest");
        let Instance::First(first) = claim_as(name) else {
            panic!("the first copy was refused");
        };
        let (tx, rx) = mpsc::channel();
        first.on_show_request(move || {
            let _ = tx.send(());
        });
        for _ in 0..2 {
            let Instance::Another(second) = claim_as(name) else {
                panic!("the second copy did not notice the first");
            };
            second.show();
            assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
        }
    }
}
