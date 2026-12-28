//! Mandatory access controls for Astra's native process and primary-token objects.

use std::{ffi::c_void, mem::size_of, ptr::null_mut};
use windows::{
    core::{Error, Owned, Result, BOOL},
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, E_ACCESSDENIED, HANDLE},
        Security::{
            GetAce, GetKernelObjectSecurity, GetSecurityDescriptorSacl, SetKernelObjectSecurity,
            ACE_HEADER, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
            SYSTEM_MANDATORY_LABEL_ACE, TOKEN_ACCESS_MASK,
        },
        System::{
            SystemServices::{
                SYSTEM_MANDATORY_LABEL_ACE_TYPE, SYSTEM_MANDATORY_LABEL_NO_EXECUTE_UP,
                SYSTEM_MANDATORY_LABEL_NO_READ_UP, SYSTEM_MANDATORY_LABEL_NO_WRITE_UP,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
        },
    },
};
use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, WRITE_OWNER};

const REQUIRED: u32 = SYSTEM_MANDATORY_LABEL_NO_READ_UP
    | SYSTEM_MANDATORY_LABEL_NO_WRITE_UP
    | SYSTEM_MANDATORY_LABEL_NO_EXECUTE_UP;

pub(super) fn harden() -> Result<()> {
    // SAFETY: The process pseudo-handle is borrowed.
    let process = unsafe { GetCurrentProcess() };
    let stage = |name, error: Error| Error::new(error.code(), format!("{name} ({error})"));
    let token = open_self_token(process, READ_CONTROL)
        .map_err(|error| stage("Open Astra primary token for label query", error))?;
    strengthen_label(process, || Ok(None))
        .map_err(|error| stage("Verify Astra process-object label", error))?;
    strengthen_label(*token, || open_self_token(process, WRITE_OWNER).map(Some))
        .map_err(|error| stage("Verify Astra primary-token object label", error))
}

fn open_self_token(process: HANDLE, access: u32) -> Result<Owned<HANDLE>> {
    let mut token = HANDLE::default();
    // SAFETY: On success OpenProcessToken fills the empty output with a new owned handle.
    unsafe {
        OpenProcessToken(process, TOKEN_ACCESS_MASK(access), &mut token)?;
        Ok(Owned::new(token))
    }
}

fn strengthen_label(
    handle: HANDLE,
    open_writer: impl FnOnce() -> Result<Option<Owned<HANDLE>>>,
) -> Result<()> {
    let mut label = LabelDescriptor::query(handle)?;
    let mask = label.mask()?;
    if *mask & REQUIRED == REQUIRED {
        return Ok(());
    }
    *mask |= REQUIRED;
    {
        let writer = open_writer()?;
        let writable_handle = writer.as_ref().map_or(handle, |writer| **writer);
        // SAFETY: Supply the live descriptor from the original object. Only
        // the mandatory label is written. Its SID and the object's DACL are retained.
        unsafe {
            SetKernelObjectSecurity(
                writable_handle,
                LABEL_SECURITY_INFORMATION,
                label.descriptor(),
            )?;
        }
    }
    // Read back through the original handle before the browser continues.
    if *LabelDescriptor::query(handle)?.mask()? & REQUIRED != REQUIRED {
        return Err(Error::new(
            E_ACCESSDENIED,
            "Windows did not retain the mandatory access policy",
        ));
    }
    Ok(())
}

// GetKernelObjectSecurity returns a relative descriptor aligned on a DWORD.
struct LabelDescriptor(Vec<u32>);

impl LabelDescriptor {
    fn query(handle: HANDLE) -> Result<Self> {
        let mut length = 0;
        // SAFETY: A zero-sized query supplies no output buffer. The second
        // call supplies an aligned allocation of at least the reported size.
        unsafe {
            match GetKernelObjectSecurity(
                handle,
                LABEL_SECURITY_INFORMATION.0,
                None,
                0,
                &mut length,
            ) {
                Err(err) if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() && length != 0 => {
                }
                Err(err) => return Err(err),
                Ok(()) => return Err(E_ACCESSDENIED.into()),
            }
            let mut label = Self(vec![0; (length as usize).div_ceil(size_of::<u32>())]);
            GetKernelObjectSecurity(
                handle,
                LABEL_SECURITY_INFORMATION.0,
                Some(label.descriptor()),
                length,
                &mut length,
            )?;
            Ok(label)
        }
    }

    fn descriptor(&mut self) -> PSECURITY_DESCRIPTOR {
        PSECURITY_DESCRIPTOR(self.0.as_mut_ptr().cast())
    }

    fn mask(&mut self) -> Result<&mut u32> {
        let (mut present, mut defaulted) = (BOOL::default(), BOOL::default());
        let mut acl = null_mut();
        // SAFETY: Windows returned and validated the descriptor. The Win32
        // accessors return pointers into its storage. The returned reference
        // borrows that storage exclusively and never outlives it.
        unsafe {
            GetSecurityDescriptorSacl(self.descriptor(), &mut present, &mut acl, &mut defaulted)?;
            if present.as_bool() && !acl.is_null() {
                for index in 0..u32::from((*acl).AceCount) {
                    let mut ace: *mut c_void = null_mut();
                    GetAce(acl, index, &mut ace)?;
                    let header = &*ace.cast::<ACE_HEADER>();
                    if u32::from(header.AceType) == SYSTEM_MANDATORY_LABEL_ACE_TYPE
                        && usize::from(header.AceSize) >= size_of::<SYSTEM_MANDATORY_LABEL_ACE>()
                    {
                        return Ok(&mut (*ace.cast::<SYSTEM_MANDATORY_LABEL_ACE>()).Mask);
                    }
                }
            }
        }
        Err(Error::new(
            E_ACCESSDENIED,
            "Windows returned no mandatory access label",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS},
        Security::{DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_DUPLICATE},
    };

    #[test]
    fn verifies_a_strong_token_label_without_opening_a_writer() -> Result<()> {
        // SAFETY: Duplicate a primary token that will never be assigned to a
        // process or thread. Both test handles use explicit access masks.
        let (readable, writable) = unsafe {
            let process = GetCurrentProcess();
            let source = open_self_token(process, TOKEN_DUPLICATE.0)?;
            let mut writable = HANDLE::default();
            DuplicateTokenEx(
                *source,
                TOKEN_ACCESS_MASK(READ_CONTROL | WRITE_OWNER),
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut writable,
            )?;
            let writable = Owned::new(writable);
            let mut readable = HANDLE::default();
            DuplicateHandle(
                process,
                *writable,
                process,
                &mut readable,
                READ_CONTROL,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )?;
            (Owned::new(readable), writable)
        };

        strengthen_label(*readable, || Ok(Some(writable)))?;
        strengthen_label(*readable, || {
            panic!("already protected token requested WRITE_OWNER")
        })
    }
}
