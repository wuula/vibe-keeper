//! Narrow, audited Windows UI Automation and keyboard-input boundary.

use std::{ffi::c_void, mem::size_of, ptr::null_mut, slice};

use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, HWND, RPC_E_CHANGED_MODE},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, SAFEARRAY,
            },
            Ole::{
                SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElemsize,
                SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
            },
        },
        UI::{
            Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationElement},
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
                KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY,
                VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_TAB,
                VK_UP,
            },
            WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow},
        },
    },
    core::Error as WindowsError,
};

use crate::{KeyInput, PlatformError, PlatformErrorCode};

use super::native_session;

const MAX_RUNTIME_ID_PARTS: usize = 64;

struct ComApartment {
    uninitialize: bool,
}

impl ComApartment {
    #[allow(unsafe_code)]
    fn initialize() -> Result<Self, PlatformError> {
        // SAFETY: the null reserved pointer and documented multithreaded model are valid. A thread
        // already initialized in another model can still use its existing apartment, so only a
        // successful initialization is balanced by `CoUninitialize`.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_ok() {
            Ok(Self { uninitialize: true })
        } else if result == RPC_E_CHANGED_MODE {
            Ok(Self {
                uninitialize: false,
            })
        } else {
            Err(automation_error_code(result, "initialize UI Automation"))
        }
    }
}

impl Drop for ComApartment {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: this object owns one successful `CoInitializeEx` call on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) struct AutomationSession {
    // Fields intentionally drop in this order: the COM interface is released before its apartment.
    automation: IUIAutomation,
    _apartment: ComApartment,
}

impl AutomationSession {
    #[allow(unsafe_code)]
    pub(super) fn new() -> Result<Self, PlatformError> {
        let apartment = ComApartment::initialize()?;
        // SAFETY: `CUIAutomation` is an in-process COM class and the requested interface type is
        // fixed by the assignment. The apartment remains initialized for the interface lifetime.
        let automation = unsafe {
            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|error| automation_error(&error, "create UI Automation client"))?;
        Ok(Self {
            automation,
            _apartment: apartment,
        })
    }

    pub(super) fn runtime_id(&self, native_window_id: u64) -> Result<Vec<i32>, PlatformError> {
        let element = self.element(native_window_id)?;
        runtime_id(&element)
    }

    pub(super) fn focus(
        &self,
        native_window_id: u64,
        expected_runtime_id: &[i32],
    ) -> Result<(), PlatformError> {
        self.prepare_target(native_window_id, expected_runtime_id)
            .map(|_| ())
    }

    pub(super) fn send_text(
        &self,
        native_window_id: u64,
        expected_runtime_id: &[i32],
        text: &str,
    ) -> Result<(), PlatformError> {
        let _element = self.prepare_target(native_window_id, expected_runtime_id)?;
        let mut inputs = Vec::with_capacity(text.encode_utf16().count().saturating_mul(2));
        for code_unit in text.encode_utf16() {
            inputs.push(unicode_input(code_unit, false));
            inputs.push(unicode_input(code_unit, true));
        }
        self.deliver_inputs(native_window_id, expected_runtime_id, &inputs, None)
    }

    pub(super) fn send_key(
        &self,
        native_window_id: u64,
        expected_runtime_id: &[i32],
        key: &KeyInput,
    ) -> Result<(), PlatformError> {
        let _element = self.prepare_target(native_window_id, expected_runtime_id)?;
        let inputs = key_inputs(key)?;
        let modifier_to_release = matches!(key, KeyInput::Control(_)).then_some(VK_CONTROL);
        self.deliver_inputs(
            native_window_id,
            expected_runtime_id,
            &inputs,
            modifier_to_release,
        )
    }

    #[allow(unsafe_code)]
    fn element(&self, native_window_id: u64) -> Result<IUIAutomationElement, PlatformError> {
        let address = usize::try_from(native_window_id)
            .map_err(|_| identity_error("invalid Windows window handle"))?;
        if address == 0 {
            return Err(identity_error("invalid Windows window handle"));
        }
        let window = HWND(address as *mut c_void);
        // SAFETY: the value is an opaque HWND previously obtained from `EnumWindows`; UI
        // Automation validates liveness and returns an error if it disappeared or is inaccessible.
        unsafe { self.automation.ElementFromHandle(window) }
            .map_err(|error| automation_error(&error, "resolve UI Automation window"))
    }

    #[allow(unsafe_code)]
    fn prepare_target(
        &self,
        native_window_id: u64,
        expected_runtime_id: &[i32],
    ) -> Result<IUIAutomationElement, PlatformError> {
        native_session::require_interactive_desktop()?;
        let element = self.element(native_window_id)?;
        verify_runtime_id(&element, expected_runtime_id)?;
        let window = hwnd(native_window_id)?;

        // SAFETY: `window` is an opaque live handle confirmed by UI Automation. Both calls are
        // bounded window-focus requests and do not retain the handle or any pointer.
        let _ = unsafe { SetForegroundWindow(window) };
        // SAFETY: `element` is a live COM interface bound to the same verified top-level HWND.
        unsafe { element.SetFocus() }
            .map_err(|error| automation_error(&error, "focus UI Automation window"))?;

        // SAFETY: this query returns an opaque handle and has no side effects.
        if unsafe { GetForegroundWindow() } != window {
            return Err(PlatformError::new(
                PlatformErrorCode::PermissionDenied,
                "Windows foreground activation was denied",
                false,
            ));
        }
        verify_runtime_id(&element, expected_runtime_id)?;
        Ok(element)
    }

    #[allow(unsafe_code)]
    fn deliver_inputs(
        &self,
        native_window_id: u64,
        expected_runtime_id: &[i32],
        inputs: &[INPUT],
        modifier_to_release: Option<VIRTUAL_KEY>,
    ) -> Result<(), PlatformError> {
        native_session::require_interactive_desktop()?;
        if inputs.is_empty() {
            return Err(invalid_input("window input is empty"));
        }
        let element = self.element(native_window_id)?;
        verify_runtime_id(&element, expected_runtime_id)?;
        let window = hwnd(native_window_id)?;
        // SAFETY: this query returns the current opaque foreground handle without retaining it.
        if unsafe { GetForegroundWindow() } != window {
            return Err(identity_error("window focus changed before input"));
        }

        let input_size = i32::try_from(size_of::<INPUT>())
            .map_err(|_| invalid_input("invalid Windows input record size"))?;
        // SAFETY: `inputs` is a live slice of initialized keyboard `INPUT` records and `input_size`
        // is exactly the ABI size required by `SendInput`. The API copies the slice synchronously.
        let delivered = unsafe { SendInput(inputs, input_size) };
        let expected = u32::try_from(inputs.len())
            .map_err(|_| invalid_input("too many Windows input records"))?;
        if delivered == 0 {
            return Err(PlatformError::new(
                PlatformErrorCode::PermissionDenied,
                "Windows rejected synthetic window input",
                false,
            ));
        }
        if delivered != expected {
            // A partial modifier sequence can leave a global key pressed. Only attempt a key-up
            // while the same target is still foreground and retains its UIA identity; otherwise a
            // cleanup event could itself be delivered to an unrelated user window.
            if let Some(modifier) = modifier_to_release
                && unsafe { GetForegroundWindow() } == window
                && runtime_id(&element).as_deref() == Ok(expected_runtime_id)
            {
                let release = [virtual_key_input(modifier, true, false)];
                // SAFETY: this initialized one-record slice has the same ABI and synchronous-copy
                // lifetime as the primary call above. Its result cannot make the original outcome
                // known, so it is intentionally ignored.
                let _ = unsafe { SendInput(&release, input_size) };
            }
            return Err(PlatformError::new(
                PlatformErrorCode::Io,
                "Windows window input outcome is unknown",
                false,
            ));
        }

        // A focus or UIA identity change after successful delivery means the target outcome cannot
        // be proven. Callers must treat this error as unknown and must not replay the input.
        // SAFETY: this is the same side-effect-free foreground query used above.
        if unsafe { GetForegroundWindow() } != window
            || runtime_id(&element).as_deref() != Ok(expected_runtime_id)
        {
            return Err(PlatformError::new(
                PlatformErrorCode::Io,
                "Windows window input outcome is unknown",
                false,
            ));
        }
        Ok(())
    }
}

fn hwnd(native_window_id: u64) -> Result<HWND, PlatformError> {
    let address = usize::try_from(native_window_id)
        .map_err(|_| identity_error("invalid Windows window handle"))?;
    if address == 0 {
        Err(identity_error("invalid Windows window handle"))
    } else {
        Ok(HWND(address as *mut c_void))
    }
}

fn verify_runtime_id(
    element: &IUIAutomationElement,
    expected_runtime_id: &[i32],
) -> Result<(), PlatformError> {
    if expected_runtime_id.is_empty() || runtime_id(element)?.as_slice() != expected_runtime_id {
        Err(identity_error(
            "UI Automation identity changed before operation",
        ))
    } else {
        Ok(())
    }
}

#[allow(unsafe_code)]
fn runtime_id(element: &IUIAutomationElement) -> Result<Vec<i32>, PlatformError> {
    // SAFETY: the COM method writes one owned SAFEARRAY pointer. The wrapper below destroys it once
    // after validating its dimensions, element size and bounds.
    let array = unsafe { element.GetRuntimeId() }
        .map_err(|error| automation_error(&error, "read UI Automation runtime identity"))?;
    let array = OwnedSafeArray::new(array)?;
    array.to_i32_vec()
}

struct OwnedSafeArray(*mut SAFEARRAY);

impl OwnedSafeArray {
    fn new(array: *mut SAFEARRAY) -> Result<Self, PlatformError> {
        if array.is_null() {
            Err(identity_error("UI Automation runtime identity is empty"))
        } else {
            Ok(Self(array))
        }
    }

    #[allow(unsafe_code)]
    fn to_i32_vec(&self) -> Result<Vec<i32>, PlatformError> {
        // SAFETY: `self.0` is a live SAFEARRAY owned by this object. These calls only inspect its
        // metadata and validate a one-dimensional i32 layout before data access.
        let dimensions = unsafe { SafeArrayGetDim(self.0) };
        let element_size = unsafe { SafeArrayGetElemsize(self.0) };
        if dimensions != 1 || element_size != u32::try_from(size_of::<i32>()).unwrap_or(0) {
            return Err(identity_error(
                "UI Automation runtime identity has an invalid layout",
            ));
        }
        // SAFETY: dimension 1 exists and both functions write no caller-owned memory.
        let lower = unsafe { SafeArrayGetLBound(self.0, 1) }
            .map_err(|error| automation_error(&error, "read UI Automation identity bounds"))?;
        // SAFETY: same validated dimension and owned SAFEARRAY as above.
        let upper = unsafe { SafeArrayGetUBound(self.0, 1) }
            .map_err(|error| automation_error(&error, "read UI Automation identity bounds"))?;
        let length = upper
            .checked_sub(lower)
            .and_then(|span| span.checked_add(1))
            .and_then(|length| usize::try_from(length).ok())
            .filter(|length| (1..=MAX_RUNTIME_ID_PARTS).contains(length))
            .ok_or_else(|| identity_error("UI Automation runtime identity has invalid bounds"))?;

        let mut data = null_mut();
        // SAFETY: `data` is a valid out pointer and the owned SAFEARRAY stays live and locked until
        // the access guard is dropped.
        unsafe { SafeArrayAccessData(self.0, &raw mut data) }
            .map_err(|error| automation_error(&error, "access UI Automation runtime identity"))?;
        let access = SafeArrayAccess {
            array: self.0,
            data: data.cast::<i32>(),
            length,
        };
        access.to_vec()
    }
}

impl Drop for OwnedSafeArray {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this object uniquely owns the array returned by `GetRuntimeId` and destroys it
        // exactly once after any access guard has been dropped.
        let _ = unsafe { SafeArrayDestroy(self.0) };
    }
}

struct SafeArrayAccess {
    array: *mut SAFEARRAY,
    data: *const i32,
    length: usize,
}

impl SafeArrayAccess {
    #[allow(unsafe_code)]
    fn to_vec(&self) -> Result<Vec<i32>, PlatformError> {
        if self.data.is_null() {
            return Err(identity_error("UI Automation runtime identity is empty"));
        }
        // SAFETY: `SafeArrayAccessData` returned this pointer for `length` validated i32 elements;
        // the SAFEARRAY remains locked for the lifetime of this guard.
        Ok(unsafe { slice::from_raw_parts(self.data, self.length) }.to_vec())
    }
}

impl Drop for SafeArrayAccess {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this guard owns one successful `SafeArrayAccessData` lock and releases it once.
        let _ = unsafe { SafeArrayUnaccessData(self.array) };
    }
}

fn unicode_input(code_unit: u16, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    keyboard_input(VIRTUAL_KEY(0), code_unit, flags)
}

fn key_inputs(key: &KeyInput) -> Result<Vec<INPUT>, PlatformError> {
    let (key_code, extended) = match key {
        KeyInput::Enter => (VK_RETURN, false),
        KeyInput::Escape => (VK_ESCAPE, false),
        KeyInput::Named(name) if name == "tab" => (VK_TAB, false),
        KeyInput::Named(name) if name == "backspace" => (VK_BACK, false),
        KeyInput::Named(name) if name == "left" => (VK_LEFT, true),
        KeyInput::Named(name) if name == "right" => (VK_RIGHT, true),
        KeyInput::Named(name) if name == "down" => (VK_DOWN, true),
        KeyInput::Named(name) if name == "up" => (VK_UP, true),
        KeyInput::Control(character)
            if character.is_ascii_alphabetic() && character.is_ascii_lowercase() =>
        {
            let key_code = VIRTUAL_KEY(u16::from(*character as u8 - b'a' + b'A'));
            return Ok(vec![
                virtual_key_input(VK_CONTROL, false, false),
                virtual_key_input(key_code, false, false),
                virtual_key_input(key_code, true, false),
                virtual_key_input(VK_CONTROL, true, false),
            ]);
        }
        KeyInput::Control(_) => return Err(invalid_input("unsupported control key")),
        KeyInput::Named(_) => return Err(invalid_input("unsupported named key")),
    };
    Ok(vec![
        virtual_key_input(key_code, false, extended),
        virtual_key_input(key_code, true, extended),
    ])
}

fn virtual_key_input(key_code: VIRTUAL_KEY, key_up: bool, extended: bool) -> INPUT {
    let mut flags = if extended {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS::default()
    };
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    keyboard_input(key_code, 0, flags)
}

fn keyboard_input(key_code: VIRTUAL_KEY, scan_code: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key_code,
                wScan: scan_code,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn automation_error(error: &WindowsError, operation: &'static str) -> PlatformError {
    automation_error_code(error.code(), operation)
}

fn automation_error_code(code: windows::core::HRESULT, operation: &'static str) -> PlatformError {
    if code == E_ACCESSDENIED {
        PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            format!("{operation} was denied"),
            false,
        )
    } else {
        PlatformError::new(
            PlatformErrorCode::Unavailable,
            format!("{operation} is unavailable"),
            true,
        )
    }
}

fn identity_error(message: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::IdentityMismatch, message, false)
}

fn invalid_input(message: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::InvalidInput, message, false)
}
