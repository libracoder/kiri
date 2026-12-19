//! Secrets Kiri keeps for itself, such as sandbox providers' keys: in the
//! login Keychain on macOS (generic passwords under one service per app),
//! elsewhere in a file only the user can read. Kiri Dev keeps the file on macOS
//! too: each local build is signed anew, and the Keychain asked for the login
//! password at every rebuild, once per key.
//! A secret never goes into a log, an event or a response.

use std::io;

/// The secret `name` holds in `group`, if any.
pub fn get(group: &str, name: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    if !crate::flavor::dev() {
        return keychain::get(&service(group), name);
    }
    file::get(&service(group), name)
}

/// Keeps `value` as `name` in `group`; an empty value removes it.
pub fn set(group: &str, name: &str, value: &str) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    if !crate::flavor::dev() {
        if value.is_empty() {
            keychain::delete(&service(group), name);
            return Ok(());
        }
        return keychain::set(&service(group), name, value);
    }
    if value.is_empty() {
        file::delete(&service(group), name);
        Ok(())
    } else {
        file::set(&service(group), name, value)
    }
}

fn service(group: &str) -> String {
    format!("{} {group}", crate::flavor::APP.get())
}

#[cfg(target_os = "macos")]
mod keychain {
    use std::ffi::c_void;
    use std::io;
    use std::ptr::null;

    type Ref = *const c_void;
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFBooleanTrue: Ref;
        fn CFDictionaryCreate(
            alloc: Ref,
            keys: *const Ref,
            values: *const Ref,
            n: isize,
            kcb: *const u8,
            vcb: *const u8,
        ) -> Ref;
        fn CFStringCreateWithBytes(
            alloc: Ref,
            bytes: *const u8,
            n: isize,
            encoding: u32,
            external: u8,
        ) -> Ref;
        fn CFDataCreate(alloc: Ref, bytes: *const u8, n: isize) -> Ref;
        fn CFDataGetLength(d: Ref) -> isize;
        fn CFDataGetBytePtr(d: Ref) -> *const u8;
        fn CFGetTypeID(r: Ref) -> usize;
        fn CFDataGetTypeID() -> usize;
        fn CFRelease(r: Ref);
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: Ref;
        static kSecClassGenericPassword: Ref;
        static kSecAttrService: Ref;
        static kSecAttrAccount: Ref;
        static kSecValueData: Ref;
        static kSecReturnData: Ref;
        static kSecMatchLimit: Ref;
        static kSecMatchLimitOne: Ref;
        fn SecItemAdd(attributes: Ref, result: *mut Ref) -> i32;
        fn SecItemCopyMatching(query: Ref, result: *mut Ref) -> i32;
        fn SecItemDelete(query: Ref) -> i32;
    }

    /// A Core Foundation object of ours, released when dropped.
    struct Cf(Ref);

    impl Drop for Cf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: an object this code created or was given to own.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn string(s: &str) -> Cf {
        // SAFETY: the bytes and their length, UTF-8.
        Cf(unsafe { CFStringCreateWithBytes(null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }

    /// A dictionary of CF values; it retains them, so they may go after.
    fn dict(pairs: &[(Ref, Ref)]) -> Cf {
        let keys: Vec<Ref> = pairs.iter().map(|p| p.0).collect();
        let values: Vec<Ref> = pairs.iter().map(|p| p.1).collect();
        // SAFETY: two arrays of n CF objects, with the CFType callbacks.
        Cf(unsafe {
            CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                pairs.len() as isize,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        })
    }

    /// The item's class, service and account, the pairs every call starts from.
    fn item(service: &Cf, account: &Cf) -> Vec<(Ref, Ref)> {
        // SAFETY: reading the framework's constant keys.
        unsafe {
            vec![
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
            ]
        }
    }

    pub fn get(service: &str, account: &str) -> Option<String> {
        let (service, account) = (string(service), string(account));
        let mut pairs = item(&service, &account);
        // SAFETY: reading the framework's constant keys.
        pairs.extend(unsafe {
            [
                (kSecReturnData, kCFBooleanTrue),
                (kSecMatchLimit, kSecMatchLimitOne),
            ]
        });
        let query = dict(&pairs);
        let mut out: Ref = null();
        // SAFETY: a query dictionary and a place for the result, which we then own.
        if unsafe { SecItemCopyMatching(query.0, &mut out) } != 0 {
            return None;
        }
        let data = Cf(out);
        // SAFETY: type-checked before use as a CFData.
        let bytes = unsafe {
            if data.0.is_null() || CFGetTypeID(data.0) != CFDataGetTypeID() {
                return None;
            }
            let n = CFDataGetLength(data.0) as usize;
            if n == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(CFDataGetBytePtr(data.0), n).to_vec()
            }
        };
        String::from_utf8(bytes).ok()
    }

    pub fn set(service: &str, account: &str, value: &str) -> io::Result<()> {
        delete(service, account);
        let (s, a) = (string(service), string(account));
        // SAFETY: the bytes and their length; CFData copies them.
        let data = Cf(unsafe { CFDataCreate(null(), value.as_ptr(), value.len() as isize) });
        let mut pairs = item(&s, &a);
        // SAFETY: reading the framework's constant key.
        pairs.push((unsafe { kSecValueData }, data.0));
        let attrs = dict(&pairs);
        // SAFETY: an attributes dictionary; no result asked for.
        match unsafe { SecItemAdd(attrs.0, std::ptr::null_mut()) } {
            0 => Ok(()),
            s => Err(io::Error::other(format!("Keychain error {s}"))),
        }
    }

    pub fn delete(service: &str, account: &str) {
        let (s, a) = (string(service), string(account));
        let query = dict(&item(&s, &a));
        // SAFETY: a query dictionary.
        let _ = unsafe { SecItemDelete(query.0) };
    }
}

/// A JSON file in Kiri's state directory, readable by the user alone.
mod file {
    use std::io;
    use std::path::PathBuf;

    use serde_json::{Map, Value};

    fn path() -> io::Result<PathBuf> {
        let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?;
        Ok(PathBuf::from(home)
            .join(crate::flavor::STATE.get())
            .join("secrets.json"))
    }

    fn read() -> Map<String, Value> {
        path()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn write(doc: Map<String, Value>) -> io::Result<()> {
        let path = path()?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, Value::Object(doc).to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(tmp, path)
    }

    pub fn get(service: &str, account: &str) -> Option<String> {
        read()
            .get(service)?
            .get(account)?
            .as_str()
            .map(str::to_owned)
    }

    pub fn set(service: &str, account: &str, value: &str) -> io::Result<()> {
        let mut doc = read();
        let group = doc
            .entry(service)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(m) = group {
            m.insert(account.to_owned(), Value::String(value.to_owned()));
        }
        write(doc)
    }

    pub fn delete(service: &str, account: &str) {
        let mut doc = read();
        if let Some(Value::Object(m)) = doc.get_mut(service) {
            m.remove(account);
        }
        let _ = write(doc);
    }
}
