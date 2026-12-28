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
    // SAFETY: The process pseudo-handle is borrowed. The new token handle
    // has only the rights needed to read and write its mandatory label.
    let (process, token) = unsafe {
        let process = GetCurrentProcess();
        let mut token = HANDLE::default();
        OpenProcessToken(
            process,
            TOKEN_ACCESS_MASK(READ_CONTROL | WRITE_OWNER),
            &mut token,
        )?;
        (process, Owned::new(token))
    };
    strengthen_label(process)?;
    strengthen_label(*token)
}

fn strengthen_label(handle: HANDLE) -> Result<()> {
    let mut label = LabelDescriptor::query(handle)?;
    let mask = label.mask()?;
    if *mask & REQUIRED == REQUIRED {
        return Ok(());
    }
    *mask |= REQUIRED;
    // SAFETY: Supply the live descriptor from this object. Only the
    // mandatory label is written. Its SID and the object's DACL are retained.
    unsafe { SetKernelObjectSecurity(handle, LABEL_SECURITY_INFORMATION, label.descriptor())? };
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
