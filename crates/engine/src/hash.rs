//! SHA-256 for file data. Every downloaded byte is hashed twice: once for its
//! recovery block and once for the whole file. Windows' own implementation is
//! markedly faster than portable code on processors without SHA instructions.
use sha2::Digest;

#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_HASH_HANDLE, BCRYPT_HASH_REUSABLE_FLAG, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash,
    BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
};

pub struct Sha256(State);
enum State {
    #[cfg(windows)]
    System(BCRYPT_HASH_HANDLE),
    Portable(Box<sha2::Sha256>),
}
// The handle is owned by this value and CNG hash objects have no thread affinity.
#[cfg(windows)]
unsafe impl Send for Sha256 {}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}
impl Sha256 {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            let mut handle = std::ptr::null_mut();
            // Windows allocates and owns the object behind the handle.
            let status = unsafe {
                BCryptCreateHash(
                    BCRYPT_SHA256_ALG_HANDLE,
                    &mut handle,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                    0,
                    BCRYPT_HASH_REUSABLE_FLAG,
                )
            };
            if status == 0 {
                return Self(State::System(handle));
            }
        }
        Self(State::Portable(Default::default()))
    }
    pub fn update(&mut self, data: &[u8]) {
        match &mut self.0 {
            #[cfg(windows)]
            State::System(handle) => {
                for part in data.chunks(1 << 30) {
                    let status =
                        unsafe { BCryptHashData(*handle, part.as_ptr(), part.len() as u32, 0) };
                    // Only a corrupted handle can fail here; never continue with a
                    // digest that silently skipped data.
                    assert_eq!(status, 0, "file hashing failed");
                }
            }
            State::Portable(hash) => hash.update(data),
        }
    }
    /// The lowercase digest of everything so far. The value is empty again afterwards.
    pub fn finish(&mut self) -> String {
        match &mut self.0 {
            #[cfg(windows)]
            State::System(handle) => {
                let mut digest = [0u8; 32];
                let status = unsafe {
                    BCryptFinishHash(*handle, digest.as_mut_ptr(), digest.len() as u32, 0)
                };
                assert_eq!(status, 0, "file hashing failed");
                digest.iter().map(|byte| format!("{byte:02x}")).collect()
            }
            State::Portable(hash) => format!("{:x}", hash.finalize_reset()),
        }
    }
    pub fn of(data: &[u8]) -> String {
        let mut hash = Self::new();
        hash.update(data);
        hash.finish()
    }
}
#[cfg(windows)]
impl Drop for Sha256 {
    fn drop(&mut self) {
        if let State::System(handle) = self.0 {
            unsafe {
                BCryptDestroyHash(handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_and_portable_digests_agree_for_any_chunking_and_reuse() {
        let data: Vec<u8> = (0..300_007u32).map(|n| (n * 31 % 251) as u8).collect();
        let mut system = Sha256::new();
        #[cfg(windows)]
        assert!(matches!(system.0, State::System(_)));
        let mut portable = Sha256(State::Portable(Default::default()));
        for size in [1, 63, 64, 65, 4096, 300_007] {
            for chunk in data[..size.max(1000)].chunks(size) {
                system.update(chunk);
                portable.update(chunk);
            }
            let expected = format!("{:x}", sha2::Sha256::digest(&data[..size.max(1000)]));
            // Both start again from empty after each digest.
            assert_eq!(system.finish(), expected);
            assert_eq!(portable.finish(), expected);
        }
        assert_eq!(
            Sha256::of(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
