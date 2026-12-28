use std::{
    io::{self, Read},
    ptr::{null, null_mut},
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_HASH_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE,
};

struct HashHandle(BCRYPT_HASH_HANDLE);

impl Drop for HashHandle {
    fn drop(&mut self) {
        // SAFETY: this handle was created successfully and is owned here.
        unsafe { BCryptDestroyHash(self.0) };
    }
}

pub(crate) fn sha256(mut data: impl Read) -> io::Result<[u8; 32]> {
    let mut handle = null_mut();
    // SAFETY: handle is a writable output and CNG manages the hash storage.
    check_status(unsafe {
        BCryptCreateHash(
            BCRYPT_SHA256_ALG_HANDLE,
            &mut handle,
            null_mut(),
            0,
            null(),
            0,
            0,
        )
    })?;
    let handle = HashHandle(handle);

    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = data.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let chunk = &buffer[..count];
        // SAFETY: CNG reads only the initialized bytes in this chunk.
        check_status(unsafe { BCryptHashData(handle.0, chunk.as_ptr(), chunk.len() as u32, 0) })?;
    }

    let mut digest = [0_u8; 32];
    // SAFETY: SHA-256 writes exactly 32 bytes to this buffer.
    check_status(unsafe {
        BCryptFinishHash(handle.0, digest.as_mut_ptr(), digest.len() as u32, 0)
    })?;
    Ok(digest)
}

fn check_status(status: i32) -> io::Result<()> {
    if status < 0 {
        return Err(io::Error::other(format!(
            "Windows CNG status {status:#010x}"
        )));
    }
    Ok(())
}
