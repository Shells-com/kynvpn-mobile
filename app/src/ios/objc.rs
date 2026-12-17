//! The little of the Objective-C runtime the iOS side needs: sending
//! messages, a few Foundation values, and blocks both ways.

use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};

pub type Id = *mut c_void;
pub type Sel = *mut c_void;
pub const NIL: Id = std::ptr::null_mut();

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    pub fn objc_getClass(name: *const c_char) -> Id;
    pub fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    pub fn objc_registerClassPair(cls: Id);
    pub fn class_addMethod(cls: Id, name: Sel, imp: *const c_void, types: *const c_char) -> bool;
    pub fn sel_registerName(name: *const c_char) -> Sel;
    pub fn objc_msgSend();
    pub fn objc_autoreleasePoolPush() -> *mut c_void;
    pub fn objc_autoreleasePoolPop(pool: *mut c_void);
}

unsafe extern "C" {
    /// The class of a block that captures nothing.
    pub static _NSConcreteGlobalBlock: c_void;
    fn _Block_copy(block: *const c_void) -> *mut c_void;
    fn _Block_release(block: *const c_void);
}

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn NSLog(format: Id, ...);
}

// Loaded with the process, so their classes are there to look up.
#[link(name = "NetworkExtension", kind = "framework")]
unsafe extern "C" {
    /// Posted when a VPN connection's status changes.
    pub static NEVPNStatusDidChangeNotification: Id;
}

pub fn sel(name: &CStr) -> Sel {
    unsafe { sel_registerName(name.as_ptr()) }
}

pub fn class(name: &CStr) -> Id {
    unsafe { objc_getClass(name.as_ptr()) }
}

/// Send a message: `msg!(Ret: object, c"selector:with:", Type: arg, Type: arg)`.
///
/// The types are the method's C types (`Id`, `bool`, `isize`, …): on arm64
/// `objc_msgSend` is called as the method itself would be.
macro_rules! msg {
    ($ret:ty : $obj:expr, $sel:expr $(, $ty:ty : $arg:expr)* $(,)?) => {{
        let f: unsafe extern "C" fn(
            $crate::ios::objc::Id,
            $crate::ios::objc::Sel
            $(, $ty)*
        ) -> $ret = std::mem::transmute($crate::ios::objc::objc_msgSend as *const std::ffi::c_void);
        f($obj, $crate::ios::objc::sel($sel) $(, $arg)*)
    }};
}

/// Run `f` inside an autorelease pool: for threads of our own, which have
/// none.
pub fn autoreleasepool<R>(f: impl FnOnce() -> R) -> R {
    struct Pool(*mut c_void);
    impl Drop for Pool {
        fn drop(&mut self) {
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }
    let _pool = Pool(unsafe { objc_autoreleasePoolPush() });
    f()
}

// ---- Foundation values (all autoreleased) ----------------------------------------

pub fn nsstring(s: &str) -> Id {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    unsafe { msg!(Id: class(c"NSString"), c"stringWithUTF8String:", *const c_char: c.as_ptr()) }
}

/// An `NSString`'s text; empty for nil.
pub fn string(ns: Id) -> String {
    if ns.is_null() {
        return String::new();
    }
    let p = unsafe { msg!(*const c_char: ns, c"UTF8String") };
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

pub fn nsarray(items: &[Id]) -> Id {
    unsafe {
        msg!(
            Id: class(c"NSArray"),
            c"arrayWithObjects:count:",
            *const Id: items.as_ptr(),
            usize: items.len()
        )
    }
}

pub fn nsstrings<S: AsRef<str>>(items: &[S]) -> Id {
    let ids: Vec<Id> = items.iter().map(|s| nsstring(s.as_ref())).collect();
    nsarray(&ids)
}

pub fn nsnumber(n: i64) -> Id {
    unsafe { msg!(Id: class(c"NSNumber"), c"numberWithLongLong:", i64: n) }
}

pub fn nsdata(bytes: &[u8]) -> Id {
    unsafe {
        msg!(
            Id: class(c"NSData"),
            c"dataWithBytes:length:",
            *const u8: bytes.as_ptr(),
            usize: bytes.len()
        )
    }
}

/// An `NSData`'s bytes; empty for nil.
pub fn data(ns: Id) -> Vec<u8> {
    if ns.is_null() {
        return Vec::new();
    }
    unsafe {
        let len = msg!(usize: ns, c"length");
        let ptr = msg!(*const u8: ns, c"bytes");
        if ptr.is_null() || len == 0 {
            return Vec::new();
        }
        std::slice::from_raw_parts(ptr, len).to_vec()
    }
}

/// An `NSError` saying `message`.
pub fn nserror(message: &str) -> Id {
    unsafe {
        let info = msg!(
            Id: class(c"NSDictionary"),
            c"dictionaryWithObject:forKey:",
            Id: nsstring(message),
            Id: nsstring("NSLocalizedDescription")
        );
        msg!(
            Id: class(c"NSError"),
            c"errorWithDomain:code:userInfo:",
            Id: nsstring("com.kynvpn.app"),
            isize: 1,
            Id: info
        )
    }
}

/// What an `NSError` says, with its domain and code for the log.
pub fn error_text(error: Id) -> String {
    if error.is_null() {
        return String::new();
    }
    unsafe {
        format!(
            "{} ({} {})",
            string(msg!(Id: error, c"localizedDescription")),
            string(msg!(Id: error, c"domain")),
            msg!(isize: error, c"code"),
        )
    }
}

pub fn retain(obj: Id) -> Id {
    if obj.is_null() {
        return obj;
    }
    unsafe { msg!(Id: obj, c"retain") }
}

pub fn release(obj: Id) {
    if !obj.is_null() {
        unsafe { msg!((): obj, c"release") };
    }
}

/// A line in the system log.
pub fn log(message: &str) {
    autoreleasepool(|| unsafe {
        NSLog(nsstring("%@"), nsstring(&format!("kynvpn: {message}")));
    });
}

// ---- Blocks ----------------------------------------------------------------------

/// What every block literal starts with.
#[repr(C)]
pub struct Block<F> {
    pub isa: *const c_void,
    pub flags: c_int,
    pub reserved: c_int,
    pub invoke: F,
    pub descriptor: *const BlockDescriptor,
}

#[repr(C)]
pub struct BlockDescriptor {
    pub reserved: c_ulong,
    pub size: c_ulong,
}

// A global block is immutable and captures nothing.
unsafe impl<F> Sync for Block<F> {}
unsafe impl Sync for BlockDescriptor {}

/// `BLOCK_IS_GLOBAL`: no captures, never copied or freed.
pub const BLOCK_IS_GLOBAL: c_int = 1 << 28;

/// The descriptor of every block here: the literal's size, nothing to copy.
pub static BLOCK_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: 32,
};

/// A block that captures nothing, as a static: `global_block!(NAME:
/// fn(Id, Id) = function)`, where `function` is an `unsafe extern "C" fn`
/// taking the block itself first. What such a block needs from outside it
/// finds in statics.
macro_rules! global_block {
    ($name:ident : fn($($ty:ty),*) = $f:path) => {
        static $name: $crate::ios::objc::Block<unsafe extern "C" fn($($ty),*)> =
            $crate::ios::objc::Block {
                isa: &raw const $crate::ios::objc::_NSConcreteGlobalBlock,
                flags: $crate::ios::objc::BLOCK_IS_GLOBAL,
                reserved: 0,
                invoke: $f,
                descriptor: &$crate::ios::objc::BLOCK_DESCRIPTOR,
            };
    };
}

/// A global block as the object to hand to Objective-C.
pub fn block_id<F>(block: &'static Block<F>) -> Id {
    block as *const Block<F> as Id
}

/// A block someone handed us, kept until it is called (once) or dropped.
pub struct OwnedBlock(Id);

// Blocks are made to be called from any thread.
unsafe impl Send for OwnedBlock {}

impl OwnedBlock {
    /// Copy `block` to the heap, as a block kept past its call must be.
    pub fn copy(block: Id) -> Option<Self> {
        if block.is_null() {
            return None;
        }
        let copied = unsafe { _Block_copy(block) };
        (!copied.is_null()).then_some(Self(copied))
    }

    fn invoke(&self) -> *const c_void {
        unsafe { (*(self.0 as *const Block<*const c_void>)).invoke }
    }

    /// Call a `^(void)`.
    pub fn call0(self) {
        let f: unsafe extern "C" fn(Id) = unsafe { std::mem::transmute(self.invoke()) };
        unsafe { f(self.0) };
    }

    /// Call a block taking one object: `^(NSError *)`, `^(NSData *)`.
    pub fn call1(self, arg: Id) {
        let f: unsafe extern "C" fn(Id, Id) = unsafe { std::mem::transmute(self.invoke()) };
        unsafe { f(self.0, arg) };
    }
}

impl Drop for OwnedBlock {
    fn drop(&mut self) {
        unsafe { _Block_release(self.0) };
    }
}
