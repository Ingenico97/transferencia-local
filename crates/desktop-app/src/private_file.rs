//! Files with secrets or private records, that only the current Windows user can read.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

/// Replace a file in one step. The new one belongs to the current user and nobody else
/// can read it from the moment it exists.
pub fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7().simple()));
    let result = create_private(&temp)
        .and_then(|mut file| {
            file.write_all(content)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(windows)]
pub fn create_private(path: &Path) -> io::Result<File> {
    use std::os::windows::io::FromRawHandle;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    };

    // Owner: the user. Protected from inheritance (`P`), with full access for the user only.
    let sid = current_user_sid()?;
    let rules = HSTRING::from(format!("O:{sid}D:P(A;;FA;;;{sid})"));
    let name = HSTRING::from(path);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the strings are NUL-terminated and outlive the calls; `descriptor` is allocated by
    // Windows, used only while valid and freed once; the handle is owned only by the `File`.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &rules,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateFileW(
            &name,
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        );
        let _ = LocalFree(HLOCAL(descriptor.0));
        Ok(File::from_raw_handle(handle?.0))
    }
}

#[cfg(windows)]
pub fn current_user_sid() -> io::Result<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // SAFETY: the buffer has the size Windows asked for and the alignment of `TOKEN_USER`, and
    // outlives the SID that points into it; the handle and the string are released once.
    unsafe {
        let mut process = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut process)?;
        let mut size = 0u32;
        // Fails on purpose: it only tells the size.
        let _ = GetTokenInformation(process, TokenUser, None, 0, &mut size);
        let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let read = GetTokenInformation(
            process,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        );
        let _ = CloseHandle(process);
        read?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = text.to_string();
        let _ = LocalFree(HLOCAL(text.0.cast()));
        sid.map_err(io::Error::other)
    }
}

#[cfg(unix)]
pub fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}
