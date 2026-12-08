//! Hand-written bindings to the vendored ViGEmClient, for the calls padwire uses, under safe wrappers.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;

use crate::backend::{Error, FeedbackHub};
use crate::report::{self, Ds4ReportEx, XinputSlots, XusbReport};
use crate::state::{Feedback, PadKind};

const VIGEM_ERROR_NONE: u32 = 0x2000_0000;
const VIGEM_ERROR_BUS_NOT_FOUND: u32 = 0xE000_0001;
const VIGEM_ERROR_TIMED_OUT: u32 = 0xE000_0018;

#[repr(C)]
struct ClientT {
    _opaque: [u8; 0],
}

#[repr(C)]
struct TargetT {
    _opaque: [u8; 0],
}

/// `DS4_OUTPUT_BUFFER`, the raw output report a game wrote.
#[repr(C)]
struct Ds4OutputBuffer([u8; 64]);

type X360Notification = extern "system" fn(
    client: *mut ClientT,
    target: *mut TargetT,
    large_motor: u8,
    small_motor: u8,
    led_number: u8,
    user_data: *mut c_void,
);

unsafe extern "C" {
    fn vigem_alloc() -> *mut ClientT;
    fn vigem_free(vigem: *mut ClientT);
    fn vigem_connect(vigem: *mut ClientT) -> u32;
    fn vigem_disconnect(vigem: *mut ClientT);
    fn vigem_target_x360_alloc() -> *mut TargetT;
    fn vigem_target_ds4_alloc() -> *mut TargetT;
    fn vigem_target_free(target: *mut TargetT);
    fn vigem_target_add(vigem: *mut ClientT, target: *mut TargetT) -> u32;
    fn vigem_target_remove(vigem: *mut ClientT, target: *mut TargetT) -> u32;
    fn vigem_target_x360_register_notification(
        vigem: *mut ClientT,
        target: *mut TargetT,
        notification: X360Notification,
        user_data: *mut c_void,
    ) -> u32;
    fn vigem_target_x360_unregister_notification(target: *mut TargetT);
    fn vigem_target_x360_get_user_index(
        vigem: *mut ClientT,
        target: *mut TargetT,
        index: *mut u32,
    ) -> u32;
    fn vigem_target_x360_update(
        vigem: *mut ClientT,
        target: *mut TargetT,
        report: XusbReport,
    ) -> u32;
    fn vigem_target_ds4_update_ex(
        vigem: *mut ClientT,
        target: *mut TargetT,
        report: Ds4ReportEx,
    ) -> u32;
    fn vigem_target_ds4_await_output_report_timeout(
        vigem: *mut ClientT,
        target: *mut TargetT,
        milliseconds: u32,
        buffer: *mut Ds4OutputBuffer,
    ) -> u32;
}

/// `XINPUT_VIBRATION`.
#[repr(C)]
struct XinputVibration {
    left: u16,
    right: u16,
}

// raw-dylib names the DLL Windows ships, which mingw's import libraries may not.
#[link(name = "xinput1_4", kind = "raw-dylib")]
unsafe extern "system" {
    fn XInputSetState(user_index: u32, vibration: *mut XinputVibration) -> u32;
    fn XInputGetState(user_index: u32, state: *mut XinputState) -> u32;
}

/// `XINPUT_STATE`, whose `XINPUT_GAMEPAD` has the layout of `XUSB_REPORT`.
#[repr(C)]
#[derive(Default)]
struct XinputState {
    packet: u32,
    gamepad: XusbReport,
}

fn check(code: u32) -> Result<(), Error> {
    if code == VIGEM_ERROR_NONE {
        Ok(())
    } else {
        Err(Error::Vigem(code))
    }
}

pub struct Client(NonNull<ClientT>);

// SAFETY: ViGEmClient guards its client state internally and Sunshine calls it from several threads.
unsafe impl Send for Client {}
// SAFETY: as for Send, every call through a shared reference goes to ViGEmClient's own locking.
unsafe impl Sync for Client {}

impl Client {
    pub fn connect() -> Result<Arc<Self>, Error> {
        // SAFETY: vigem_alloc takes no arguments and returns null or an owned client.
        let ptr = NonNull::new(unsafe { vigem_alloc() }).ok_or(Error::OutOfMemory)?;
        let client = Self(ptr);
        // SAFETY: the client was just allocated and is connected once.
        match unsafe { vigem_connect(client.0.as_ptr()) } {
            VIGEM_ERROR_BUS_NOT_FOUND => return Err(Error::BusNotFound),
            code => check(code)?,
        }
        Ok(Arc::new(client))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: each Target keeps an Arc of its Client, so this runs after the last target is freed.
        unsafe {
            vigem_disconnect(self.0.as_ptr());
            vigem_free(self.0.as_ptr());
        }
    }
}

/// A plugged-in virtual pad, unplugged and freed on drop.
pub struct Target {
    client: Arc<Client>,
    ptr: NonNull<TargetT>,
    kind: PadKind,
    notifying: bool,
}

// SAFETY: a target is only a handle that ViGEmClient calls take alongside its client.
unsafe impl Send for Target {}
// SAFETY: the DS4 output wait and updates may run at once, as ViGEmClient's own docs suggest.
unsafe impl Sync for Target {}

impl Target {
    pub fn plug(client: &Arc<Client>, kind: PadKind) -> Result<Self, Error> {
        // SAFETY: both allocators take no arguments and return null or an owned target.
        let raw = unsafe {
            match kind {
                PadKind::X360 => vigem_target_x360_alloc(),
                PadKind::Ds4 => vigem_target_ds4_alloc(),
            }
        };
        let ptr = NonNull::new(raw).ok_or(Error::OutOfMemory)?;
        // SAFETY: the client is connected and the target freshly allocated.
        let added = check(unsafe { vigem_target_add(client.0.as_ptr(), ptr.as_ptr()) });
        if let Err(e) = added {
            // SAFETY: the target was never added, so freeing it is all that remains.
            unsafe { vigem_target_free(ptr.as_ptr()) };
            return Err(e);
        }
        Ok(Self {
            client: Arc::clone(client),
            ptr,
            kind,
            notifying: false,
        })
    }

    /// Identifies this pad to a `FeedbackHub`, never zero.
    pub fn id(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    pub fn update_x360(&self, report: XusbReport) -> Result<(), Error> {
        // SAFETY: client and target are live, and ViGEmClient rejects a target of the wrong type.
        check(unsafe {
            vigem_target_x360_update(self.client.0.as_ptr(), self.ptr.as_ptr(), report)
        })
    }

    pub fn update_ds4(&self, report: Ds4ReportEx) -> Result<(), Error> {
        // SAFETY: client and target are live, and ViGEmClient rejects a target of the wrong type.
        check(unsafe {
            vigem_target_ds4_update_ex(self.client.0.as_ptr(), self.ptr.as_ptr(), report)
        })
    }

    /// Waits up to `ms` for the next DS4 output report, returning `None` on timeout.
    pub fn await_ds4_output(&self, ms: u32) -> Result<Option<[u8; 64]>, Error> {
        let mut buf = Ds4OutputBuffer([0; 64]);
        // SAFETY: client and target are live, and buf is a 64-byte buffer as the call requires.
        let code = unsafe {
            vigem_target_ds4_await_output_report_timeout(
                self.client.0.as_ptr(),
                self.ptr.as_ptr(),
                ms,
                &raw mut buf,
            )
        };
        match code {
            VIGEM_ERROR_TIMED_OUT => Ok(None),
            code => check(code).map(|()| Some(buf.0)),
        }
    }

    /// Sends Xbox 360 rumble to the hub, which is never freed, since ViGEmClient detaches its notification thread.
    pub fn notify_x360(&mut self, hub: &'static FeedbackHub) -> Result<(), Error> {
        let user = std::ptr::from_ref(hub).cast_mut().cast::<c_void>();
        // SAFETY: the callback matches EVT_VIGEM_X360_NOTIFICATION and user points at a 'static hub.
        check(unsafe {
            vigem_target_x360_register_notification(
                self.client.0.as_ptr(),
                self.ptr.as_ptr(),
                x360_notification,
                user,
            )
        })?;
        self.notifying = true;
        Ok(())
    }

    pub fn kind(&self) -> PadKind {
        self.kind
    }

    /// Whether Windows has started this Xbox 360 pad, which ViGEmBus's user index call waits for.
    /// The index it returns can name another pad's slot, so only its success is read.
    pub fn started(&self) -> bool {
        let mut index = 0u32;
        // SAFETY: client and target are live, and index is a valid out pointer.
        check(unsafe {
            vigem_target_x360_get_user_index(
                self.client.0.as_ptr(),
                self.ptr.as_ptr(),
                &raw mut index,
            )
        })
        .is_ok()
    }

    /// What XInput reads from each slot, as a game would.
    pub fn xinput_slots() -> XinputSlots {
        std::array::from_fn(|slot| {
            let mut state = XinputState::default();
            // SAFETY: state is a valid XINPUT_STATE for XInput to fill.
            (unsafe { XInputGetState(slot as u32, &raw mut state) } == 0).then_some(state.gamepad)
        })
    }

    /// The one XInput slot that reads `sent`, the report last sent to this Xbox 360 pad.
    /// ViGEmBus's user index said 0 for a second pad in slot 1, which rumbled the other pad.
    pub fn xinput_slot(sent: &XusbReport) -> Result<u32, Error> {
        report::only_slot(&Self::xinput_slots(), sent).ok_or(Error::SlotUnknown)
    }

    /// Sets the motors of the pad in this XInput slot, the path a game's rumble takes.
    pub fn xinput_rumble(index: u32, left: u16, right: u16) -> Result<(), Error> {
        let mut vibration = XinputVibration { left, right };
        // SAFETY: vibration is a valid XINPUT_VIBRATION for the duration of the call.
        match unsafe { XInputSetState(index, &raw mut vibration) } {
            0 => Ok(()),
            code => Err(Error::Xinput(code)),
        }
    }
}

extern "system" fn x360_notification(
    _client: *mut ClientT,
    target: *mut TargetT,
    large_motor: u8,
    small_motor: u8,
    _led_number: u8,
    user_data: *mut c_void,
) {
    // SAFETY: notify_x360 registered a pointer to a FeedbackHub that is never freed.
    let hub = unsafe { &*user_data.cast::<FeedbackHub>() };
    hub.offer(
        target as usize,
        Feedback {
            large: large_motor,
            small: small_motor,
            lightbar: None,
        },
    );
}

impl Drop for Target {
    fn drop(&mut self) {
        // SAFETY: nothing else holds the target once it drops, and the client is still connected.
        unsafe {
            if self.notifying {
                vigem_target_x360_unregister_notification(self.ptr.as_ptr());
            }
            vigem_target_remove(self.client.0.as_ptr(), self.ptr.as_ptr());
            vigem_target_free(self.ptr.as_ptr());
        }
    }
}
