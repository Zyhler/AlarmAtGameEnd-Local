use std::io;

#[cfg(windows)]
pub(super) fn protect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: input remains readable for the call; output is initialized and freed with LocalFree.
    let success = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    copy_and_free(output)
}

#[cfg(windows)]
pub(super) fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: input remains readable for the call; optional outputs are null; allocated output is freed.
    let success = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    copy_and_free(output)
}

#[cfg(windows)]
fn copy_and_free(
    blob: windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB,
) -> io::Result<Vec<u8>> {
    if blob.pbData.is_null() {
        return if blob.cbData == 0 {
            Ok(Vec::new())
        } else {
            Err(io::Error::other(
                "Windows returned an invalid protected-state allocation",
            ))
        };
    }
    // SAFETY: Windows returned cbData readable bytes owned by this call, released exactly once below.
    let bytes = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize) }.to_vec();
    // SAFETY: CryptProtectData/CryptUnprotectData require LocalFree for their output allocations.
    unsafe {
        windows_sys::Win32::Foundation::LocalFree(blob.pbData.cast());
    }
    Ok(bytes)
}

#[cfg(not(windows))]
pub(super) fn protect(_bytes: &[u8]) -> io::Result<Vec<u8>> {
    Err(io::Error::other(
        "Persistent extension credentials currently require Windows DPAPI",
    ))
}

#[cfg(not(windows))]
pub(super) fn unprotect(_bytes: &[u8]) -> io::Result<Vec<u8>> {
    Err(io::Error::other(
        "Persistent extension credentials currently require Windows DPAPI",
    ))
}
