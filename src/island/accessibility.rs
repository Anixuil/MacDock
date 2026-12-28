//! UI Automation for WinDock's owner-drawn menu bar and island. The UI thread
//! publishes the visible tree. COM clients see values, never pointers to App.
//! A posted message is only a wakeup for a checked, expiring pending action.
#![allow(non_snake_case, non_upper_case_globals)]
mod nullable;
mod tree;

use nullable::{Fragment, Root, Simple};
use std::{
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Instant,
};
use tree::{Key, Operation, Registry, Tree};
use windows::{
    core::{implement, Error, IUnknown, Interface, Result, HRESULT, VARIANT},
    Win32::{
        Foundation::{E_OUTOFMEMORY, HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::{
            Com::SAFEARRAY,
            Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement},
            Variant::VT_I4,
        },
        UI::{
            Accessibility::*,
            Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::{
                GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, WM_APP,
            },
        },
    },
};

pub(crate) const INVOKE: u32 = WM_APP + 179;
pub(crate) const FOCUS: u32 = WM_APP + 180;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Element {
    /// Zero means readable only, in particular for real approval decisions.
    pub id: u32,
    pub name: String,
    /// Physical screen coordinates clipped to the visible part of this control.
    pub bounds: RECT,
    pub checked: Option<bool>,
    pub focused: bool,
}

fn registry() -> MutexGuard<'static, Registry> {
    static ALL: OnceLock<Mutex<Registry>> = OnceLock::new();
    ALL.get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn visible(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid == std::process::id() && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
    }
}

fn enabled(hwnd: HWND) -> bool {
    visible(hwnd) && unsafe { IsWindowEnabled(hwnd).as_bool() }
}

pub(crate) fn update(hwnd: HWND, name: &str, items: Vec<Element>) {
    if hwnd.is_invalid() {
        return;
    }
    if items.is_empty() {
        remove(hwnd);
        return;
    }
    let diff = registry().publish(hwnd.0 as isize, name, items);
    let Some(diff) = diff else {
        return;
    };
    if !diff.structure && diff.focus.is_none() && diff.toggles.is_empty() {
        return;
    }
    // Calling UI Automation may re-enter WM_GETOBJECT. No registry lock may
    // remain held, including when producing an event during a paint callback.
    unsafe {
        if !UiaClientsAreListening().as_bool() || !visible(hwnd) {
            return;
        }
        if diff.structure {
            let _ = UiaRaiseStructureChangedEvent(
                &simple(diff.tree.root),
                StructureChangeType_ChildrenInvalidated,
                std::ptr::null_mut(),
                0,
            );
        }
        for (key, checked) in diff.toggles {
            let _ = UiaRaiseAutomationPropertyChangedEvent(
                &simple(key),
                UIA_ToggleToggleStatePropertyId,
                &VARIANT::from(toggle(!checked).0),
                &VARIANT::from(toggle(checked).0),
            );
        }
        if let Some(key) = diff.focus {
            let _ = UiaRaiseAutomationEvent(&simple(key), UIA_AutomationFocusChangedEventId);
        }
    }
}

pub(crate) fn remove(hwnd: HWND) {
    let existed = registry().remove(hwnd.0 as isize);
    if existed {
        // Release the HWND-to-provider association, including on HWND reuse.
        unsafe {
            let _ = UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None);
        }
    }
}

pub(crate) fn get_object(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if lp.0 as i32 != UiaRootObjectId || !visible(hwnd) {
        return None;
    }
    let tree = registry().read(hwnd.0 as isize)?;
    let root = simple(tree.root);
    Some(unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, &root) })
}

fn take(hwnd: HWND, id: u32, op: Operation) -> bool {
    let accepted = registry().take(hwnd.0 as isize, id, op, Instant::now());
    accepted && id != 0 && enabled(hwnd)
}

pub(crate) fn take_invoke(hwnd: HWND, id: u32) -> bool {
    take(hwnd, id, Operation::Invoke)
}
pub(crate) fn take_focus(hwnd: HWND, id: u32) -> bool {
    take(hwnd, id, Operation::Focus)
}

fn unavailable() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}
fn invalid() -> Error {
    Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32))
}

// The corresponding optional out pointer was initialised to NULL in nullable.rs.
fn no_value<T>() -> Result<T> {
    Err(Error::empty())
}

fn snapshot(key: Key) -> Result<Arc<Tree>> {
    let view = registry().resolve(key).ok_or_else(unavailable)?;
    if !visible(HWND(key.window as _)) {
        return Err(unavailable());
    }
    Ok(view)
}

fn post(key: Key, op: Operation) -> Result<()> {
    let hwnd = HWND(key.window as _);
    if !enabled(hwnd) {
        return Err(Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTENABLED as i32)));
    }
    let id = registry().issue(key, op, Instant::now()).ok_or_else(invalid)?;
    let msg = match op {
        Operation::Invoke => INVOKE,
        Operation::Focus => FOCUS,
    };
    let sent = unsafe { PostMessageW(hwnd, msg, WPARAM(id as usize), LPARAM(0)) };
    if sent.is_err() {
        registry().withdraw(key, op);
    }
    sent
}

#[implement(Simple, Fragment, Root)]
struct Container {
    key: Key,
}
#[implement(Simple, Fragment)]
struct Child {
    key: Key,
}
#[implement(IInvokeProvider)]
struct Invoke {
    key: Key,
}
#[implement(IToggleProvider)]
struct Switch {
    key: Key,
}

fn simple(key: Key) -> IRawElementProviderSimple {
    let provider: Simple = if key.is_root() {
        Container { key }.into()
    } else {
        Child { key }.into()
    };
    provider.0
}
fn fragment(key: Key) -> IRawElementProviderFragment {
    let provider: Fragment = if key.is_root() {
        Container { key }.into()
    } else {
        Child { key }.into()
    };
    provider.0
}
fn root(key: Key) -> IRawElementProviderFragmentRoot {
    let provider: Root = Container { key: key.root() }.into();
    provider.0
}
fn toggle(on: bool) -> ToggleState {
    if on {
        ToggleState_On
    } else {
        ToggleState_Off
    }
}

fn properties(tree: &Tree, key: Key, property: UIA_PROPERTY_ID, is_enabled: bool) -> Result<VARIANT> {
    let item = tree.item(key);
    if !key.is_root() && item.is_none() {
        return Err(unavailable());
    }
    let name = item.map_or(tree.name.as_str(), |e| e.name.as_str());
    let interactive = item.is_some_and(|e| e.id != 0);
    let checked = item.and_then(|e| e.checked);
    let control_type = if key.is_root() {
        UIA_PaneControlTypeId
    } else if !interactive {
        UIA_TextControlTypeId
    } else if checked.is_some() {
        UIA_CheckBoxControlTypeId
    } else {
        UIA_ButtonControlTypeId
    };
    Ok(match property {
        UIA_NamePropertyId => VARIANT::from(name),
        UIA_ControlTypePropertyId => VARIANT::from(control_type.0),
        UIA_IsContentElementPropertyId | UIA_IsControlElementPropertyId => VARIANT::from(true),
        UIA_IsOffscreenPropertyId | UIA_IsPasswordPropertyId => VARIANT::from(false),
        UIA_IsEnabledPropertyId => VARIANT::from(is_enabled),
        UIA_HasKeyboardFocusPropertyId => VARIANT::from(item.is_some_and(|e| e.focused)),
        UIA_IsKeyboardFocusablePropertyId => VARIANT::from(interactive && is_enabled),
        UIA_IsInvokePatternAvailablePropertyId => VARIANT::from(interactive && checked.is_none()),
        UIA_IsTogglePatternAvailablePropertyId => VARIANT::from(interactive && checked.is_some()),
        UIA_ToggleToggleStatePropertyId if interactive && checked.is_some() => {
            VARIANT::from(toggle(checked == Some(true)).0)
        }
        UIA_FrameworkIdPropertyId => VARIANT::from("Win32"),
        UIA_ClassNamePropertyId => VARIANT::from("WinDock.Island"),
        UIA_ProcessIdPropertyId => VARIANT::from(std::process::id() as i32),
        UIA_AutomationIdPropertyId => {
            let id = match item {
                Some(e) if interactive => format!("WinDock.Island.Item.{}", e.id),
                Some(_) => format!("WinDock.Island.Text.{}", key.node),
                None => "WinDock.Island".into(),
            };
            VARIANT::from(id.as_str())
        }
        _ => VARIANT::default(),
    })
}

fn runtime_id(key: Key) -> Result<*mut SAFEARRAY> {
    if key.is_root() {
        return Ok(std::ptr::null_mut());
    }
    // UIA supplies the window's identity. Both halves of the monotonically
    // increasing node key survive on a long-lived desktop.
    let parts = [
        UiaAppendRuntimeId as i32,
        (key.node >> 32) as i32,
        key.node as i32,
    ];
    unsafe {
        let array = SafeArrayCreateVector(VT_I4, 0, parts.len() as u32);
        if array.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        for (i, value) in parts.into_iter().enumerate() {
            if let Err(e) = SafeArrayPutElement(array, &(i as i32), (&value as *const i32).cast()) {
                let _ = SafeArrayDestroy(array);
                return Err(e);
            }
        }
        Ok(array)
    }
}

fn pattern(key: Key, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
    let tree = snapshot(key)?;
    let Some(item) = tree.item(key).filter(|item| item.id != 0) else {
        return no_value();
    };
    match (pattern, item.checked) {
        (UIA_InvokePatternId, None) => {
            let action: IInvokeProvider = Invoke { key }.into();
            action.cast()
        }
        (UIA_TogglePatternId, Some(_)) => {
            let action: IToggleProvider = Switch { key }.into();
            action.cast()
        }
        _ => no_value(),
    }
}

macro_rules! common {
    ($implementation:ty) => {
        impl IRawElementProviderSimple_Impl for $implementation {
            fn ProviderOptions(&self) -> Result<ProviderOptions> {
                Ok(ProviderOptions_ServerSideProvider)
            }
            fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
                if !self.key.is_root() {
                    return no_value();
                }
                snapshot(self.key)?;
                unsafe { UiaHostProviderFromHwnd(HWND(self.key.window as _)) }
            }
            fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> Result<IUnknown> {
                pattern(self.key, patternid)
            }
            fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> Result<VARIANT> {
                let tree = snapshot(self.key)?;
                properties(&tree, self.key, propertyid, unsafe {
                    IsWindowEnabled(HWND(self.key.window as _)).as_bool()
                })
            }
        }

        impl IRawElementProviderFragment_Impl for $implementation {
            fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
                let tree = snapshot(self.key)?;
                match tree.navigate(self.key, direction) {
                    Some(k) => Ok(fragment(k)),
                    None => no_value(),
                }
            }
            fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
                runtime_id(self.key)
            }
            fn BoundingRectangle(&self) -> Result<UiaRect> {
                let tree = snapshot(self.key)?;
                let r = tree.item(self.key).map_or(tree.bounds, |e| e.bounds);
                Ok(UiaRect {
                    left: r.left as f64,
                    top: r.top as f64,
                    width: r.right as f64 - r.left as f64,
                    height: r.bottom as f64 - r.top as f64,
                })
            }
            fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
                Ok(std::ptr::null_mut())
            }
            fn SetFocus(&self) -> Result<()> {
                let tree = snapshot(self.key)?;
                let target = if self.key.is_root() {
                    tree.focus()
                        .or_else(|| tree.items.iter().find(|n| n.data.id != 0).map(|n| n.key))
                        .ok_or_else(invalid)?
                } else {
                    self.key
                };
                post(target, Operation::Focus)
            }
            fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
                snapshot(self.key)?;
                Ok(root(self.key))
            }
        }
    };
}
common!(Container_Impl);
common!(Child_Impl);

impl IRawElementProviderFragmentRoot_Impl for Container_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        match snapshot(self.key)?.at(x, y) {
            Some(k) => Ok(fragment(k)),
            None => no_value(),
        }
    }
    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        match snapshot(self.key)?.focus() {
            Some(k) => Ok(fragment(k)),
            None => no_value(),
        }
    }
}

impl IInvokeProvider_Impl for Invoke_Impl {
    fn Invoke(&self) -> Result<()> {
        post(self.key, Operation::Invoke)
    }
}
impl IToggleProvider_Impl for Switch_Impl {
    fn Toggle(&self) -> Result<()> {
        post(self.key, Operation::Invoke)
    }
    fn ToggleState(&self) -> Result<ToggleState> {
        snapshot(self.key)?
            .item(self.key)
            .and_then(|e| e.checked)
            .map(toggle)
            .ok_or_else(invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_child_host_clears_even_an_uninitialized_com_output() {
        // A fragment below a host never supplies another host HWND.
        // Exercise the generated ABI only, with no desktop and no clients.
        let view = simple(Key {
            window: 0,
            instance: 1,
            node: 4,
        });
        let mut result = std::ptr::NonNull::<std::ffi::c_void>::dangling().as_ptr();
        let code = unsafe { (view.vtable().HostRawElementProvider)(view.as_raw(), &mut result) };
        assert_eq!(code, HRESULT(0));
        assert!(result.is_null());
        assert!(view.cast::<IRawElementProviderFragment>().is_ok());
        assert!(view.cast::<IRawElementProviderFragmentRoot>().is_err());
    }

    #[test]
    fn role_and_toggle_properties_match_only_visible_controls() {
        let mut registry = Registry::default();
        let item = |id, checked| Element {
            id,
            name: "Test".into(),
            bounds: RECT {
                left: 0,
                top: 0,
                right: 2,
                bottom: 3,
            },
            checked,
            focused: false,
        };
        let tree = registry
            .publish(
                27,
                "Panel",
                vec![item(0, None), item(3, Some(true)), item(7, None)],
            )
            .unwrap()
            .tree;
        let value = |i: usize, property| properties(&tree, tree.items[i].key, property, true).unwrap();
        assert_eq!(
            i32::try_from(&value(0, UIA_ControlTypePropertyId)).unwrap(),
            UIA_TextControlTypeId.0
        );
        assert!(!bool::try_from(&value(0, UIA_IsInvokePatternAvailablePropertyId)).unwrap());
        assert!(bool::try_from(&value(1, UIA_IsTogglePatternAvailablePropertyId)).unwrap());
        assert_eq!(
            i32::try_from(&value(1, UIA_ToggleToggleStatePropertyId)).unwrap(),
            ToggleState_On.0
        );
        assert!(bool::try_from(&value(2, UIA_IsInvokePatternAvailablePropertyId)).unwrap());
    }
}
