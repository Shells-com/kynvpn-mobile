//! The Android side: the native half of `KynVpnService`
//! (android/java/com/kynvpn/app/KynVpnService.java).
//!
//! The service and the activity are one process and one copy of this
//! library, so what they share is plain statics here: the [`Session`] that
//! runs the tunnel, and the status the UI shows. Android may start the
//! process for the service alone (always-on VPN, at boot), in which case
//! none of Stipple's activity code has run: nothing here assumes it has.

use crate::i18n::{self, t, tf};
use crate::platform;
use crate::vpn::Observer;
use jni_sys::{
    JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6, JNIEnv, JavaVM, jboolean, jclass, jint, jobject,
    jstring, jvalue,
};
use kynvpn_core::{VpnError, VpnState, VpnStatus};
use kynvpn_tunnel::{FdTun, Interface, Platform, Session, TunDevice};
use std::ffi::{CStr, c_void};
use std::io;
use std::net::UdpSocket;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

const SERVICE_CLASS: &str = "com.kynvpn.app.KynVpnService";

// ---- Logging -------------------------------------------------------------------

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: i32, tag: *const i8, text: *const i8) -> i32;
}

/// To logcat, under the `kynvpn` tag. (`println!` only gets there once
/// Stipple's activity has started.)
pub fn log(message: &str) {
    if let Ok(text) = std::ffi::CString::new(message.replace('\0', " ")) {
        // 4: ANDROID_LOG_INFO.
        unsafe { __android_log_write(4, c"kynvpn".as_ptr().cast(), text.as_ptr().cast()) };
    }
}

// ---- What the service and the UI share --------------------------------------------

/// A JNI global reference, valid on any thread for the life of the process.
#[derive(Clone, Copy)]
struct Global(jobject);
// Global references are made to be shared between threads.
unsafe impl Send for Global {}
unsafe impl Sync for Global {}

struct Hub {
    /// The one session of the process, once the service has started.
    session: Option<Arc<Session>>,
    /// The running `KynVpnService`.
    service: Option<Global>,
    /// Its class, to call its static methods from the UI.
    class: Option<Global>,
    observer: Option<Arc<Observer>>,
    /// The status while there is no session to ask.
    last: VpnStatus,
    files_dir: Option<PathBuf>,
}

static HUB: Mutex<Hub> = Mutex::new(Hub {
    session: None,
    service: None,
    class: None,
    observer: None,
    last: VpnStatus {
        state: VpnState::Disconnected,
        error: None,
        location: None,
        country: None,
        since: None,
        rx_bytes: 0,
        tx_bytes: 0,
    },
    files_dir: None,
});

/// The VM, from whichever of our entry points ran first.
static VM: AtomicPtr<JavaVM> = AtomicPtr::new(std::ptr::null_mut());

fn hub() -> MutexGuard<'static, Hub> {
    HUB.lock().unwrap_or_else(|e| e.into_inner())
}

/// The app's files directory, as the service was told it.
pub fn files_dir() -> Option<PathBuf> {
    hub().files_dir.clone()
}

/// The status, from the session if there is one.
pub fn status() -> VpnStatus {
    let (session, last) = {
        let h = hub();
        (h.session.clone(), h.last.clone())
    };
    // Outside the lock: the session may be telling us its status.
    session.map_or(last, |s| s.status())
}

pub fn observe(observer: Observer) {
    hub().observer = Some(Arc::new(observer));
}

/// A status of the UI's own making (asking for consent, consent refused),
/// while no service runs.
pub fn set_status(status: VpnStatus) {
    let observer = {
        let mut h = hub();
        h.last = status.clone();
        h.observer.clone()
    };
    if let Some(o) = observer {
        o(status);
    }
}

// ---- JNI -----------------------------------------------------------------------

/// A `JNIEnv` of the calling thread.
#[derive(Clone, Copy)]
struct Env(*mut JNIEnv);

/// Call a function of the `JNIEnv`'s table. jni-sys groups the table by
/// the JNI version each function arrived in; Android's is 1.6.
macro_rules! jni {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env.0).v1_6.$f)($env.0 $(, $arg)*)
    };
}

/// Call a function of the `JavaVM`'s table.
macro_rules! jvm {
    ($vm:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$vm).v1_4.$f)($vm $(, $arg)*)
    };
}

/// Detaches the thread from the VM when the thread ends, if we attached it.
struct Detach(*mut JavaVM);

impl Drop for Detach {
    fn drop(&mut self) {
        unsafe { jvm!(self.0, DetachCurrentThread) };
    }
}

// Already const: clippy's lint misreads Android's thread_local expansion.
#[allow(clippy::missing_const_for_thread_local)]
mod attached {
    use super::Detach;
    use std::cell::RefCell;
    thread_local! {
        pub(super) static ATTACHED: RefCell<Option<Detach>> = const { RefCell::new(None) };
    }
}
use attached::ATTACHED;

fn vm() -> Option<*mut JavaVM> {
    let vm = VM.load(Ordering::Acquire);
    if !vm.is_null() {
        return Some(vm);
    }
    // The activity started first: Stipple has it.
    let vm = stipple::platform::android::java_vm() as *mut JavaVM;
    (!vm.is_null()).then(|| {
        VM.store(vm, Ordering::Release);
        vm
    })
}

/// Run `f` with the calling thread's environment, attaching the thread if
/// it isn't (for good: it is detached when it ends), in a local reference
/// frame of its own so a long-lived thread doesn't pile references up.
fn with_env<R>(f: impl FnOnce(Env) -> Option<R>) -> Option<R> {
    let vm = vm()?;
    let mut env: *mut c_void = std::ptr::null_mut();
    unsafe {
        match jvm!(vm, GetEnv, &mut env, JNI_VERSION_1_6) {
            JNI_OK => {}
            JNI_EDETACHED => {
                if jvm!(vm, AttachCurrentThread, &mut env, std::ptr::null_mut()) != JNI_OK {
                    return None;
                }
                ATTACHED.with(|a| *a.borrow_mut() = Some(Detach(vm)));
            }
            _ => return None,
        }
        let env = Env(env.cast());
        if jni!(env, PushLocalFrame, 16) != 0 {
            env.clear();
            return None;
        }
        let result = f(env);
        env.clear();
        jni!(env, PopLocalFrame, std::ptr::null_mut());
        result
    }
}

impl Env {
    /// Whether a Java exception is pending; it is logged and cleared.
    fn clear(&self) -> bool {
        unsafe {
            if !jni!(self, ExceptionCheck) {
                return false;
            }
            jni!(self, ExceptionDescribe);
            jni!(self, ExceptionClear);
            true
        }
    }

    /// `obj` unless it is null or an exception is pending.
    fn ok(&self, obj: jobject) -> Option<jobject> {
        (!self.clear() && !obj.is_null()).then_some(obj)
    }

    /// A Java string. (From UTF-16: `NewStringUTF` wants Java's modified
    /// UTF-8, which isn't what Rust strings are.)
    fn string(&self, s: &str) -> Option<jstring> {
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let js = unsafe { jni!(self, NewString, utf16.as_ptr(), utf16.len() as i32) };
        self.ok(js)
    }

    /// A Java string's text; empty for null.
    fn text(&self, s: jstring) -> String {
        if s.is_null() {
            return String::new();
        }
        unsafe {
            let len = jni!(self, GetStringLength, s).max(0);
            let mut buf = vec![0u16; len as usize];
            jni!(self, GetStringRegion, s, 0, len, buf.as_mut_ptr());
            if self.clear() {
                return String::new();
            }
            String::from_utf16_lossy(&buf)
        }
    }

    fn global(&self, obj: jobject) -> Option<Global> {
        let g = unsafe { jni!(self, NewGlobalRef, obj) };
        (!g.is_null()).then_some(Global(g))
    }

    fn delete_global(&self, g: Global) {
        unsafe { jni!(self, DeleteGlobalRef, g.0) };
    }

    fn class_of(&self, obj: jobject) -> Option<jclass> {
        let c = unsafe { jni!(self, GetObjectClass, obj) };
        self.ok(c)
    }

    fn method(&self, class: jclass, name: &CStr, sig: &CStr) -> Option<jni_sys::jmethodID> {
        let id = unsafe { jni!(self, GetMethodID, class, name.as_ptr(), sig.as_ptr()) };
        (!self.clear() && !id.is_null()).then_some(id)
    }

    fn static_method(&self, class: jclass, name: &CStr, sig: &CStr) -> Option<jni_sys::jmethodID> {
        let id = unsafe { jni!(self, GetStaticMethodID, class, name.as_ptr(), sig.as_ptr()) };
        (!self.clear() && !id.is_null()).then_some(id)
    }

    /// `obj.name(args)` returning an object (null is `None`).
    fn call_object(
        &self,
        obj: jobject,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> Option<jobject> {
        let id = self.method(self.class_of(obj)?, name, sig)?;
        let r = unsafe { jni!(self, CallObjectMethodA, obj, id, args.as_ptr()) };
        self.ok(r)
    }

    /// `obj.name(args)` returning an int; `None` if it threw.
    fn call_int(&self, obj: jobject, name: &CStr, sig: &CStr, args: &[jvalue]) -> Option<jint> {
        let id = self.method(self.class_of(obj)?, name, sig)?;
        let r = unsafe { jni!(self, CallIntMethodA, obj, id, args.as_ptr()) };
        (!self.clear()).then_some(r)
    }

    fn call_bool(&self, obj: jobject, name: &CStr, sig: &CStr, args: &[jvalue]) -> Option<bool> {
        let id = self.method(self.class_of(obj)?, name, sig)?;
        let r = unsafe { jni!(self, CallBooleanMethodA, obj, id, args.as_ptr()) };
        (!self.clear()).then_some(r)
    }

    fn call_void(&self, obj: jobject, name: &CStr, sig: &CStr, args: &[jvalue]) -> Option<()> {
        let id = self.method(self.class_of(obj)?, name, sig)?;
        unsafe { jni!(self, CallVoidMethodA, obj, id, args.as_ptr()) };
        (!self.clear()).then_some(())
    }

    /// `Class.name(args)` returning an object: `Ok(None)` for null, `Err`
    /// if it threw or there is no such method.
    fn static_object(
        &self,
        class: jclass,
        name: &CStr,
        sig: &CStr,
        args: &[jvalue],
    ) -> Result<Option<jobject>, ()> {
        let id = self.static_method(class, name, sig).ok_or(())?;
        let r = unsafe { jni!(self, CallStaticObjectMethodA, class, id, args.as_ptr()) };
        if self.clear() {
            return Err(());
        }
        Ok((!r.is_null()).then_some(r))
    }

    fn static_void(&self, class: jclass, name: &CStr, sig: &CStr, args: &[jvalue]) -> Option<()> {
        let id = self.static_method(class, name, sig)?;
        unsafe { jni!(self, CallStaticVoidMethodA, class, id, args.as_ptr()) };
        (!self.clear()).then_some(())
    }

    fn static_bool(&self, class: jclass, name: &CStr, sig: &CStr, args: &[jvalue]) -> Option<bool> {
        let id = self.static_method(class, name, sig)?;
        let r = unsafe { jni!(self, CallStaticBooleanMethodA, class, id, args.as_ptr()) };
        (!self.clear()).then_some(r)
    }
}

/// The application context: Stipple's reference, kept for the process.
fn context() -> Option<jobject> {
    stipple::platform::android::application_context().map(|c| c as jobject)
}

/// `KynVpnService`'s class.
///
/// `FindClass` on a thread of our own looks in the system's class loader,
/// which doesn't have the app's classes: ask the app's (the context's).
fn service_class(env: Env) -> Option<jclass> {
    if let Some(c) = hub().class {
        return Some(c.0);
    }
    let loader = env.call_object(
        context()?,
        c"getClassLoader",
        c"()Ljava/lang/ClassLoader;",
        &[],
    )?;
    let name = env.string(SERVICE_CLASS)?;
    let class = env.call_object(
        loader,
        c"loadClass",
        c"(Ljava/lang/String;)Ljava/lang/Class;",
        &[jvalue { l: name }],
    )?;
    let global = env.global(class)?;
    let mut h = hub();
    match h.class {
        // Another thread got there first.
        Some(c) => {
            drop(h);
            env.delete_global(global);
            Some(c.0)
        }
        None => {
            h.class = Some(global);
            Some(global.0)
        }
    }
}

// ---- The UI's calls into the service's class -----------------------------------------

/// What `VpnService.prepare` said.
pub enum Consent {
    /// The user agreed before.
    Given,
    /// The intent of the system's dialog, a global reference the caller
    /// deletes with [`release`].
    Ask(*mut c_void),
}

/// Ask whether the user has allowed the VPN. `None` if Java couldn't be
/// asked at all.
pub fn consent() -> Option<Consent> {
    with_env(|env| {
        let class = service_class(env)?;
        let intent = env
            .static_object(
                class,
                c"prepareIntent",
                c"(Landroid/content/Context;)Landroid/content/Intent;",
                &[jvalue { l: context()? }],
            )
            .ok()?;
        Some(match intent {
            None => Consent::Given,
            // It outlives this frame: the caller starts it.
            Some(i) => Consent::Ask(env.global(i)?.0.cast()),
        })
    })
}

/// Delete a global reference from [`consent`].
pub fn release(global: *mut c_void) {
    with_env(|env| {
        env.delete_global(Global(global.cast()));
        Some(())
    });
}

fn call_static_with_context(name: &CStr, returns_bool: bool) -> Option<bool> {
    with_env(|env| {
        let class = service_class(env)?;
        let args = [jvalue { l: context()? }];
        if returns_bool {
            env.static_bool(class, name, c"(Landroid/content/Context;)Z", &args)
        } else {
            env.static_void(class, name, c"(Landroid/content/Context;)V", &args)
                .map(|()| true)
        }
    })
}

/// Start the service, which brings the tunnel up.
pub fn start_service() -> bool {
    call_static_with_context(c"start", false).is_some()
}

/// Ask the service to take the tunnel down and stop.
pub fn stop_service() -> bool {
    call_static_with_context(c"stop", false).is_some()
}

/// Ask the user to allow notifications, if they aren't. The answer isn't
/// waited for: the VPN works either way.
pub fn ask_notifications() {
    // An Activity's own methods are for the main thread.
    stipple::platform::android::run_on_ui_thread(|| {
        // A global reference of ours to delete.
        let Some(activity) = stipple::platform::android::activity() else {
            return;
        };
        with_env(|env| {
            let asked = service_class(env).and_then(|class| {
                env.static_void(
                    class,
                    c"askNotifications",
                    c"(Landroid/app/Activity;)V",
                    &[jvalue {
                        l: activity as jobject,
                    }],
                )
            });
            env.delete_global(Global(activity as jobject));
            asked
        });
    });
}

pub fn open_vpn_settings() -> bool {
    call_static_with_context(c"openVpnSettings", true).unwrap_or(false)
}

/// The launchable apps as JSON (`[{"package", "label"}]`).
pub fn installed_apps_json() -> Option<String> {
    with_env(|env| {
        let class = service_class(env)?;
        let json = env
            .static_object(
                class,
                c"installedApps",
                c"(Landroid/content/Context;)Ljava/lang/String;",
                &[jvalue { l: context()? }],
            )
            .ok()??;
        Some(env.text(json))
    })
}

// ---- The service's side of the session ----------------------------------------------

/// What the session asks of the running `KynVpnService`.
struct ServicePlatform;

fn service() -> Option<Global> {
    hub().service
}

/// The state as `KynVpnService.onStatus` numbers it.
fn state_code(state: VpnState) -> jint {
    match state {
        VpnState::Disconnected => 0,
        VpnState::Connecting => 1,
        VpnState::Connected => 2,
        VpnState::Reconnecting => 3,
        VpnState::Failed => 4,
    }
}

/// The notification's line for a status.
fn notification_text(status: &VpnStatus) -> String {
    match (status.state, &status.location) {
        (VpnState::Connected, Some(l)) => tf("notification.connected", &[("location", l)]),
        (VpnState::Connected, None) => t("status.connected"),
        (VpnState::Connecting, _) => t("notification.connecting"),
        (VpnState::Reconnecting, _) => t("notification.reconnecting"),
        (VpnState::Failed, _) => match &status.error {
            Some(e) => crate::model::error_text(e, VpnState::Failed),
            None => t("notification.failed"),
        },
        (VpnState::Disconnected, _) => t("notification.failed"),
    }
}

impl Platform for ServicePlatform {
    fn establish(&self, iface: &Interface) -> Result<Arc<dyn TunDevice>, String> {
        // Android blocks an address family the interface has no address,
        // route or DNS server of, with an unreachable route: connections
        // fail at once and fall back to the other family. Routing a family
        // we have no address in would only send it to a server that drops it.
        let mut iface = iface.clone();
        let (v4, v6) = (
            iface.addresses.iter().any(|a| a.is_v4()),
            iface.addresses.iter().any(|a| a.is_v6()),
        );
        iface.routes.retain(|r| if r.is_v4() { v4 } else { v6 });
        iface.dns.retain(|d| if d.is_ipv4() { v4 } else { v6 });

        let service = service().ok_or("the VPN service isn't running")?;
        let fd = with_env(|env| {
            let json = env.string(&iface.to_json())?;
            env.call_int(
                service.0,
                c"establish",
                c"(Ljava/lang/String;)I",
                &[jvalue { l: json }],
            )
        })
        .ok_or("the VPN service didn't answer")?;
        if fd < 0 {
            return Err("Android refused the VPN interface".into());
        }
        // Detached from its ParcelFileDescriptor: ours to close.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let tun = FdTun::new(fd).map_err(|e| e.to_string())?;
        Ok(Arc::new(tun))
    }

    fn protect(&self, socket: &UdpSocket) -> io::Result<()> {
        let refused = || io::Error::other("VpnService.protect refused the socket");
        let service = service().ok_or_else(refused)?;
        let protected = with_env(|env| {
            env.call_bool(
                service.0,
                c"protect",
                c"(I)Z",
                &[jvalue {
                    i: socket.as_raw_fd(),
                }],
            )
        });
        if protected == Some(true) {
            Ok(())
        } else {
            Err(refused())
        }
    }

    fn status(&self, status: &VpnStatus) {
        let (observer, service) = {
            let mut h = hub();
            h.last = status.clone();
            (h.observer.clone(), h.service)
        };
        if let Some(o) = observer {
            o(status.clone());
        }
        if let Some(service) = service {
            let text = notification_text(status);
            with_env(|env| {
                let text = env.string(&text)?;
                env.call_void(
                    service.0,
                    c"onStatus",
                    c"(ILjava/lang/String;)V",
                    &[
                        jvalue {
                            i: state_code(status.state),
                        },
                        jvalue { l: text },
                    ],
                )
            });
        }
    }
}

/// The session, made the first time the service asks for the tunnel.
fn session() -> Option<Arc<Session>> {
    if let Some(s) = hub().session.clone() {
        return Some(s);
    }
    // Not under the lock: the store reads the files directory from the hub.
    let made = Session::new(
        platform::store(),
        platform::api(),
        Arc::new(ServicePlatform),
    );
    let session = match made {
        Ok(s) => Arc::new(s),
        Err(e) => {
            log(&format!("no session: {e}"));
            return None;
        }
    };
    // The service's calls all come on the main thread: no one else made one.
    Some(hub().session.get_or_insert(session).clone())
}

// ---- KynVpnService's native methods --------------------------------------------------

/// Run a native method's body; a panic must not unwind into Java.
fn guarded(what: &str, f: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        log(&format!("{what} panicked"));
    }
}

unsafe extern "C" {
    /// Stipple's `Files` provider's `onCreate`: it does nothing but note the
    /// `JavaVM` its `JNIEnv` belongs to.
    fn Java_org_stipple_android_Files_onCreate(env: *mut c_void, this: *mut c_void) -> u8;
}

/// Called by the VM when `KynVpnService` loads this library.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn JNI_OnLoad(vm: *mut JavaVM, _reserved: *mut c_void) -> jint {
    VM.store(vm, Ordering::Release);
    JNI_VERSION_1_6
}

/// `KynVpnService.nativeInit(String filesDir, String languages)`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_kynvpn_app_KynVpnService_nativeInit(
    env: *mut JNIEnv,
    this: jobject,
    files_dir: jstring,
    languages: jstring,
) {
    guarded("nativeInit", || {
        kynvpn_tunnel::set_logger(log);
        let e = Env(env);
        unsafe {
            let mut vm = std::ptr::null_mut();
            if jni!(e, GetJavaVM, &mut vm) == JNI_OK && !vm.is_null() {
                VM.store(vm, Ordering::Release);
            }
            // Stipple learns the JavaVM from its own entry points, and
            // before Android 12 has no other way to find it. In a process
            // started for this service none of them has run, and its secure
            // store (where the account token is) would have no VM to work
            // with: enter through the one that does nothing else.
            Java_org_stipple_android_Files_onCreate(env.cast(), std::ptr::null_mut());
        }
        let dir = e.text(files_dir);
        let tags: Vec<String> = e
            .text(languages)
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let (service, class) = (e.global(this), e.class_of(this).and_then(|c| e.global(c)));
        let old = {
            let mut h = hub();
            if !dir.is_empty() {
                h.files_dir = Some(PathBuf::from(dir));
            }
            match (h.class, class) {
                (None, c) => h.class = c,
                // Already known: drop the new reference.
                (Some(_), Some(c)) => e.delete_global(c),
                (Some(_), None) => {}
            }
            std::mem::replace(&mut h.service, service)
        };
        if let Some(old) = old {
            e.delete_global(old);
        }
        if !tags.is_empty() {
            i18n::set_languages(&tags);
        }
    });
}

/// `KynVpnService.nativeConnect()`: returns at once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_kynvpn_app_KynVpnService_nativeConnect(
    _env: *mut JNIEnv,
    _this: jobject,
) {
    guarded("nativeConnect", || match session() {
        Some(s) => s.connect(),
        None => set_status(VpnStatus::failed(VpnError::Interface(
            "the tunnel couldn't be started".into(),
        ))),
    });
}

/// `KynVpnService.nativeDisconnect()`: the tunnel is down when it returns.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_kynvpn_app_KynVpnService_nativeDisconnect(
    _env: *mut JNIEnv,
    _this: jobject,
) {
    guarded("nativeDisconnect", || {
        let session = hub().session.clone();
        match session {
            Some(s) => s.disconnect(),
            None => set_status(VpnStatus::disconnected()),
        }
    });
}

/// `KynVpnService.nativeNetwork(boolean online)`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_kynvpn_app_KynVpnService_nativeNetwork(
    _env: *mut JNIEnv,
    _this: jobject,
    online: jboolean,
) {
    guarded("nativeNetwork", || {
        let session = hub().session.clone();
        if let Some(s) = session {
            s.network_changed(online);
        }
    });
}

/// `KynVpnService.nativeText(String key)`: a string of the app's catalog.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_kynvpn_app_KynVpnService_nativeText(
    env: *mut JNIEnv,
    _class: jclass,
    key: jstring,
) -> jstring {
    let e = Env(env);
    catch_unwind(AssertUnwindSafe(|| e.string(&t(&e.text(key)))))
        .ok()
        .flatten()
        .unwrap_or(std::ptr::null_mut())
}
