//! Waiting for a display, and the thread that must not be late for it.

/// Waits until `surface` has a picture free to draw into, without taking
/// it: what `wgpu::Surface::get_current_texture` waits for on a surface
/// in step with its display. `true` if the wait was made here, and that
/// call will not wait now.
///
/// The wait inside wgpu ends in work on the device, in the same call. A
/// thread that takes turns on the device (`lsr_gpu::gate`) cannot have
/// the turn for the one and not for the other, so it waits here, then
/// takes its turn and acquires.
///
/// macOS only: the layer's next drawable is taken and given back at once,
/// which blocks exactly as long as an acquire would. Elsewhere, and for a
/// window that is covered (where Metal would wait a second for nothing),
/// this returns `false` without waiting.
#[cfg(target_os = "macos")]
pub fn wait_for_picture(surface: &wgpu::Surface<'_>) -> bool {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2_quartz_core::CALayer;

    // SAFETY: the layer is only read from the hal surface, which stays
    // as it is.
    let Some(hal) = (unsafe { surface.as_hal::<wgpu::hal::api::Metal>() }) else {
        return false;
    };
    let layer = hal.render_layer().lock().clone();
    drop(hal);
    // The show's thread has no pool of its own: what the calls below
    // leave to be released later, the drawable above all, is released
    // when this one is emptied.
    autoreleasepool(|_| {
        // As wgpu does before it acquires: the window of the view this
        // layer is in, and whether any of it can be seen.
        let mut above: Option<Retained<CALayer>> = Some(Retained::into_super(layer.clone()));
        while let Some(at) = above {
            if let Some(view) = at.delegate() {
                const VISIBLE: usize = 1 << 1;
                // SAFETY: the delegate of a view's layer is the view,
                // which answers `window`; a window answers
                // `occlusionState`.
                let window: Option<Retained<objc2::runtime::NSObject>> =
                    unsafe { objc2::msg_send![&*view, window] };
                let seen: usize = match &window {
                    Some(window) => unsafe { objc2::msg_send![&**window, occlusionState] },
                    None => 0,
                };
                if seen & VISIBLE == 0 {
                    return false;
                }
                break;
            }
            above = at.superlayer();
        }
        // Taken and given back: the layer has one free when this returns.
        layer.nextDrawable().is_some()
    })
}

/// See the macOS version: nothing is waited for here.
#[cfg(not(target_os = "macos"))]
pub fn wait_for_picture(_surface: &wgpu::Surface<'_>) -> bool {
    false
}

/// Asks the system to run the calling thread before other work when it
/// wakes: for the thread that draws for a display and must not miss its
/// refresh. On macOS the user-interactive class, which the main thread of
/// an app has; on Windows the highest priority short of time-critical,
/// two steps up, as far as Windows lifts a window's thread for its input.
/// On Linux nothing yet.
pub fn draws_for_a_display() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
        }
        const USER_INTERACTIVE: u32 = 0x21;
        // SAFETY: a call of the system's with plain arguments; it changes
        // the calling thread only. A refusal leaves the thread as it was.
        let _ = unsafe { pthread_set_qos_class_self_np(USER_INTERACTIVE, 0) };
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        // SAFETY: as above: the calling thread's own pseudo handle.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn the_thread_that_draws_for_a_display_goes_first() {
        use windows::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        // On a thread of its own: the setting stays with it.
        let priority = std::thread::spawn(|| {
            super::draws_for_a_display();
            // SAFETY: reads the calling thread's own priority.
            unsafe { GetThreadPriority(GetCurrentThread()) }
        });
        assert_eq!(priority.join().unwrap(), THREAD_PRIORITY_HIGHEST.0);
    }
}
