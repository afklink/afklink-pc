//! The notification activator: the COM class Windows 10 tells of a press on our toast in Action
//! Center.
//!
//! # Why
//!
//! What Windows reports of a press on a toast, to a running program whose AUMID is registered as in
//! `toast_identity`, as measured on Windows 10 (19044) and 11 (26100):
//!
//! | `CustomActivator` in the AUMID's key | Windows 10, banner | Windows 10, Action Center | Windows 11, both |
//! |---|---|---|---|
//! | absent | `Activated` | **nothing** | `Activated` |
//! | a class this process registered | the class, then `Activated` | the class, then `Activated` | the class, then `Activated` |
//! | a class nobody registered, or an elevated process did | **nothing** | **nothing** | **nothing** |
//!
//! The class need not be registered with Windows: a running process that called
//! `CoRegisterClassObject` is enough. No `CLSID` key and no `LocalServer32` are written, so Windows
//! starts nothing for a toast pressed after AFKLink is closed, and no path to the exe is kept.
//!
//! # The rule
//!
//! The last row is worse than having no activator, so `CustomActivator` is in the key exactly when
//! this process has registered the class and the shell can reach it: Windows 10, a token that is not
//! elevated, `CoRegisterClassObject` succeeded ([`turn_on`]). Otherwise `toast_identity` removes the
//! value at start, before the first toast, and presses are reported as in the first row. A build or
//! an elevation that cannot be read counts as out of reach. Windows 11 needs no activator.
//!
//! # Trust
//!
//! Any program of the same user can call the class, with any arguments. So a call means one thing,
//! «open the main window», which starting the exe a second time does too; its arguments are neither
//! read nor logged, and nothing can be allowed, confirmed or answered through it.
//!
//! # Threads
//!
//! The class is registered on the main thread, from Tauri's `setup`: a single-threaded apartment
//! (`OleInitialize`, called by tao for the windows made before `setup`) with a message loop, alive as
//! long as the process, and so is the registration. The objects are not agile, so Windows' calls
//! arrive on that thread, through its message loop. A call only hands the press over and returns.

#![cfg_attr(
    not(windows),
    allow(
        dead_code,
        reason = "the COM side is Windows-only; the rules are tested everywhere"
    )
)]

/// The class's id. Belongs to AFKLink alone; never reuse it for another class.
const CLSID: u128 = 0xedea7a7d_9ccc_4f25_a990_5d208285b5e1;
/// [`CLSID`] as `CustomActivator` holds it.
pub(crate) const CLSID_TEXT: &str = "{EDEA7A7D-9CCC-4F25-A990-5D208285B5E1}";

/// Whether the shell needs the class and can reach it in this process; why not, for the log.
fn wanted(build: &Result<u32, String>, elevated: &Result<bool, String>) -> Result<(), String> {
    match (build, elevated) {
        (Err(e), _) => Err(format!("the Windows build is unknown ({e})")),
        (Ok(build), _) if *build >= crate::pair_prompt::WINDOWS_11_BUILD => {
            Err("Windows 11 reports presses without it".to_string())
        }
        (_, Err(e)) => Err(format!("this process's elevation is unknown ({e})")),
        (_, Ok(true)) => Err("the shell cannot reach an elevated process".to_string()),
        (Ok(_), Ok(false)) => Ok(()),
    }
}

/// On the main thread, at start: register the class where it is [`wanted`], with what a press does.
/// Whether it is registered, and so whether `CustomActivator` belongs in the key.
#[cfg(windows)]
pub(crate) fn turn_on(open_window: impl Fn() + 'static) -> bool {
    let build = crate::pair_prompt::windows_build();
    let elevated = com::process_elevated();
    if let Err(why) = wanted(&build, &elevated) {
        tracing::debug!(?build, ?elevated, "notification activator off: {why}");
        return false;
    }
    match com::register(open_window) {
        Ok(()) => {
            tracing::debug!(?build, clsid = CLSID_TEXT, "notification activator on");
            true
        }
        Err(e) => {
            tracing::warn!(
                ?build,
                hresult = %e.code(),
                "notification activator off: the class is not registered ({e}); a press on a toast \
                 in Action Center will not open the window"
            );
            false
        }
    }
}

#[cfg(windows)]
mod com {
    use std::ffi::c_void;
    use std::rc::Rc;

    use windows::core::{implement, IUnknown, Interface, Owned, Ref, Result, BOOL, GUID, PCWSTR};
    use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_POINTER, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Com::{
        CoRegisterClassObject, IClassFactory, IClassFactory_Impl, CLSCTX_LOCAL_SERVER,
        REGCLS_MULTIPLEUSE,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::UI::Notifications::{
        INotificationActivationCallback, INotificationActivationCallback_Impl,
        NOTIFICATION_USER_INPUT_DATA,
    };

    /// Makes an [`Activator`] for whoever asks.
    #[implement(IClassFactory, Agile = false)]
    pub(super) struct Factory {
        pub(super) open_window: Rc<dyn Fn()>,
    }

    /// Told of a press.
    #[implement(INotificationActivationCallback, Agile = false)]
    struct Activator {
        open_window: Rc<dyn Fn()>,
    }

    impl IClassFactory_Impl for Factory_Impl {
        /// Only the two interfaces an [`Activator`] is for. The generated `QueryInterface` answers an
        /// id private to `windows-core` too, with two pointers where COM's callers have place for one.
        fn CreateInstance(
            &self,
            outer: Ref<IUnknown>,
            iid: *const GUID,
            object: *mut *mut c_void,
        ) -> Result<()> {
            if iid.is_null() || object.is_null() {
                return Err(E_POINTER.into());
            }
            // SAFETY: checked above; COM passes a place for one interface pointer.
            unsafe { object.write(std::ptr::null_mut()) };
            if !outer.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            // SAFETY: checked above; COM passes a live id.
            let asked = unsafe { *iid };
            if asked != IUnknown::IID && asked != INotificationActivationCallback::IID {
                return Err(E_NOINTERFACE.into());
            }
            let activator: INotificationActivationCallback = Activator {
                open_window: self.open_window.clone(),
            }
            .into();
            // SAFETY: a live id and a place for one pointer; for these two ids `query` writes one.
            unsafe { activator.query(&asked, object) }.ok()
        }

        /// The process does not live for its COM clients, so there is nothing to hold.
        fn LockServer(&self, _lock: BOOL) -> Result<()> {
            Ok(())
        }
    }

    impl INotificationActivationCallback_Impl for Activator_Impl {
        /// The caller may be any program: the arguments are ignored (the module docs, «Trust»).
        fn Activate(
            &self,
            _app_id: &PCWSTR,
            _arguments: &PCWSTR,
            _input: *const NOTIFICATION_USER_INPUT_DATA,
            _input_count: u32,
        ) -> Result<()> {
            (self.open_window)();
            Ok(())
        }
    }

    /// Register the class for the rest of the process's life: its cookie, needed only to take the
    /// registration back, is dropped.
    pub(super) fn register(open_window: impl Fn() + 'static) -> Result<()> {
        let factory: IClassFactory = Factory {
            open_window: Rc::new(open_window),
        }
        .into();
        // SAFETY: a live id and a live class object, of which COM keeps its own reference.
        unsafe {
            CoRegisterClassObject(
                &GUID::from_u128(super::CLSID),
                &factory,
                CLSCTX_LOCAL_SERVER,
                REGCLS_MULTIPLEUSE,
            )
        }
        .map(|_cookie| ())
    }

    /// Whether this process's token is elevated.
    pub(super) fn process_elevated() -> std::result::Result<bool, String> {
        let mut token = HANDLE::default();
        // SAFETY: this process's own token, query access, a live output.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(|e| format!("OpenProcessToken: {e}"))?;
        // SAFETY: the handle just opened, closed here and nowhere else.
        let token = unsafe { Owned::new(token) };
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        // SAFETY: `elevation` is a live TOKEN_ELEVATION of the size given.
        unsafe {
            GetTokenInformation(
                *token,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        }
        .map_err(|e| format!("GetTokenInformation(TokenElevation): {e}"))?;
        Ok(elevation.TokenIsElevated != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN10: Result<u32, String> = Ok(19_045);

    #[test]
    fn only_an_ordinary_process_on_windows_10_has_the_activator() {
        assert_eq!(wanted(&WIN10, &Ok(false)), Ok(()));
        assert_eq!(wanted(&Ok(21_999), &Ok(false)), Ok(()));
        for build in [22_000, 26_100] {
            assert!(wanted(&Ok(build), &Ok(false)).is_err(), "{build}");
        }
        assert!(wanted(&WIN10, &Ok(true)).is_err());
    }

    #[test]
    fn what_is_unknown_counts_as_out_of_reach() {
        let unknown = || "access denied".to_string();
        assert!(wanted(&Err(unknown()), &Ok(false)).is_err());
        assert!(wanted(&WIN10, &Err(unknown())).is_err());
        assert!(wanted(&Err(unknown()), &Err(unknown())).is_err());
    }

    #[test]
    fn the_two_forms_of_the_class_id_agree() {
        assert_eq!(
            CLSID_TEXT,
            uuid::Uuid::from_u128(CLSID)
                .braced()
                .to_string()
                .to_uppercase()
        );
    }

    #[cfg(windows)]
    mod com_object {
        use std::cell::Cell;
        use std::ffi::c_void;
        use std::rc::Rc;

        use windows::core::{w, IUnknown, Interface, DYNAMIC_CAST_IID, GUID, PCWSTR};
        use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_POINTER};
        use windows::Win32::System::Com::IClassFactory;
        use windows::Win32::UI::Notifications::{
            INotificationActivationCallback, NOTIFICATION_USER_INPUT_DATA,
        };

        use super::super::com::Factory;

        fn factory() -> (IClassFactory, Rc<Cell<u32>>) {
            let opened = Rc::new(Cell::new(0));
            let count = opened.clone();
            let factory = Factory {
                open_window: Rc::new(move || count.set(count.get() + 1)),
            };
            (factory.into(), opened)
        }

        #[test]
        fn a_call_opens_the_window_once_whatever_its_arguments() {
            let (factory, opened) = factory();
            // SAFETY: a live class object of this test.
            let activator: INotificationActivationCallback =
                unsafe { factory.CreateInstance(None) }.unwrap();
            assert_eq!(opened.get(), 0, "making the object opens nothing");
            let input = [NOTIFICATION_USER_INPUT_DATA {
                Key: w!("answer"),
                Value: w!("allow"),
            }];
            // SAFETY: live strings and input.
            unsafe { activator.Activate(w!("other.app"), w!("action=allow&device=1"), &input) }
                .unwrap();
            assert_eq!(opened.get(), 1);

            // Pointers that would crash the process if read.
            let bad = PCWSTR(std::ptr::without_provenance(2));
            // SAFETY: the object is live, and it reads none of the arguments.
            let answer = unsafe {
                (Interface::vtable(&activator).Activate)(
                    activator.as_raw(),
                    bad,
                    bad,
                    std::ptr::without_provenance(8),
                    u32::MAX,
                )
            };
            assert!(answer.is_ok(), "{answer}");
            assert_eq!(opened.get(), 2);
        }

        #[test]
        fn aggregation_and_other_interfaces_are_refused() {
            let (factory, opened) = factory();
            let outer: IUnknown = factory.cast().unwrap();
            // SAFETY: a live class object and a live outer object.
            let refused = unsafe { factory.CreateInstance::<_, IUnknown>(&outer) }.unwrap_err();
            assert_eq!(refused.code(), CLASS_E_NOAGGREGATION);
            // SAFETY: as above.
            let refused = unsafe { factory.CreateInstance::<_, IClassFactory>(None) }.unwrap_err();
            assert_eq!(refused.code(), E_NOINTERFACE);
            assert_eq!(opened.get(), 0);
        }

        #[test]
        fn a_caller_gets_one_pointer_or_none() {
            let (factory, _) = factory();
            let create = |iid: *const GUID, object: *mut *mut c_void| {
                // SAFETY: a live class object; it checks both pointers for null.
                unsafe {
                    (Interface::vtable(&factory).CreateInstance)(
                        factory.as_raw(),
                        std::ptr::null_mut(),
                        iid,
                        object,
                    )
                }
            };
            let untouched = std::ptr::without_provenance_mut::<c_void>(8);
            let mut place = [untouched; 2];
            let answer = create(&DYNAMIC_CAST_IID, place.as_mut_ptr());
            assert_eq!(answer, E_NOINTERFACE);
            assert_eq!(place, [std::ptr::null_mut(), untouched]);

            assert_eq!(create(std::ptr::null(), place.as_mut_ptr()), E_POINTER);
            assert_eq!(create(&IUnknown::IID, std::ptr::null_mut()), E_POINTER);
        }
    }
}
