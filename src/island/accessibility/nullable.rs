//! UI Automation's optional provider getters return S_OK with a null *out
//! pointer for a missing item. windows 0.58 models them as Result<Interface>,
//! where a null Interface is invalid, and its generated error path leaves out
//! parameters untouched. Initialise just those slots before delegating to the
//! generated ABI. Error::empty() converts to S_OK. All COM identity, reference
//! counting, dispatch offsets and method signatures remain windows-rs's.
#![allow(non_camel_case_types, non_snake_case)]
use std::ffi::c_void;
use windows::{
    core::{Interface, GUID, HRESULT},
    Win32::{Foundation::E_POINTER, UI::Accessibility::*},
};
use windows_core::{IUnknownImpl, RuntimeName};

type Out = *mut *mut c_void;

macro_rules! nullable {
    ($name:ident,$vtable:ident,$base:ident,$base_vtable:ident,$methods:ident,
     $( $method:ident ($($arg:ident:$kind:ty),*) ),+ ) => {
        #[repr(transparent)]
        #[derive(Clone)]
        pub struct $name(pub $base);
        #[repr(transparent)]
        pub struct $vtable($base_vtable);

        // SAFETY: the wrapper and its vtable both have the exact ABI of the
        // public interface. Only method addresses (not types/order) change.
        unsafe impl Interface for $name {
            type Vtable=$vtable;
            const IID:GUID=<$base as Interface>::IID;
        }
        impl RuntimeName for $name {}
        impl $vtable{
            pub fn matches(iid:&GUID)->bool{$base_vtable::matches(iid)}

            pub const fn new<Identity:IUnknownImpl+$methods,const OFFSET:isize>()->Self{
                $(
                    unsafe extern "system" fn $method<T:IUnknownImpl+$methods,const N:isize>(
                        this:*mut c_void,$($arg:$kind,)*out:Out
                    )->HRESULT{
                        if out.is_null(){return E_POINTER;}
                        // Same caller, 'this' and dispatch offset as the original.
                        unsafe{
                            out.write(std::ptr::null_mut());
                            ($base_vtable::new::<T,N>().$method)(this,$($arg,)*out)
                        }
                    }
                )+
                let mut table=$base_vtable::new::<Identity,OFFSET>();
                $(table.$method=$method::<Identity,OFFSET>;)+
                Self(table)
            }
        }
    };
}

nullable!(Simple,Simple_Vtbl,IRawElementProviderSimple,IRawElementProviderSimple_Vtbl,
    IRawElementProviderSimple_Impl,GetPatternProvider(pattern:UIA_PATTERN_ID),HostRawElementProvider());
nullable!(Fragment,Fragment_Vtbl,IRawElementProviderFragment,IRawElementProviderFragment_Vtbl,
    IRawElementProviderFragment_Impl,Navigate(direction:NavigateDirection));
nullable!(Root,Root_Vtbl,IRawElementProviderFragmentRoot,IRawElementProviderFragmentRoot_Vtbl,
    IRawElementProviderFragmentRoot_Impl,ElementProviderFromPoint(x:f64,y:f64),GetFocus());
