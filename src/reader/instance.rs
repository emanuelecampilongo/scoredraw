// SPDX-FileCopyrightText: 2026 Emanuele Campilongo
// SPDX-License-Identifier: GPL-3.0-only

//! The Explorer launcher forwards a bounded list of PDF paths into the reader's
//! normal command loop. The receiving window never runs an action synchronously.

use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf, Prefix};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WAIT_ABANDONED, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, PostMessageW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT, SW_RESTORE,
    SendMessageTimeoutW, SetForegroundWindow, ShowWindowAsync, WM_APP, WM_COPYDATA,
};
use windows::core::{Error, PCWSTR, PWSTR, Result};

pub(crate) const OPEN_FORWARDED: u32 = WM_APP + 41;
const OPEN_PDFS_V1: usize = 0x5344_5001;
const MAX_PAYLOAD: usize = 32_768 * 2;
const MAX_PENDING: usize = 128;

thread_local! {
    static PENDING: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct Primary(HANDLE);

impl Drop for Primary {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn package_family() -> Option<Vec<u16>> {
    let mut buffer = [0; 256];
    let mut len = buffer.len() as u32;
    unsafe { GetCurrentPackageFamilyName(&mut len, Some(PWSTR(buffer.as_mut_ptr()))) }
        .ok()
        .ok()?;
    Some(buffer[..len.checked_sub(1)? as usize].to_vec())
}

fn namespace() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let explicit = std::env::var_os("SCOREDRAW_DATA_DIR");
        let profile = explicit.as_ref().map(PathBuf::from).or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("ScoreDraw"))
        });
        let mut hash = Sha256::new();
        if let Some(package) = package_family() {
            hash.update(b"package");
            for unit in package { hash.update(unit.to_le_bytes()); }
        } else {
            hash.update(b"unpackaged");
            // Standalone builds in different folders are often separate previews.
            if explicit.is_none()
                && let Ok(exe) = std::env::current_exe()
            {
                hash.update(exe.to_string_lossy().to_lowercase().as_bytes());
            }
        }
        hash.update([0]);
        if let Some(profile) = profile {
            let absolute = std::path::absolute(&profile).unwrap_or(profile);
            hash.update(absolute.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase().as_bytes());
        }
        let digest = hash.finalize();
        let fingerprint: String = digest[..16].iter().map(|byte| format!("{byte:02x}")).collect();
        format!("ScoreDraw.Reader.{fingerprint}")
    })
}

pub(crate) fn class_name() -> Vec<u16> {
    wide(namespace())
}

fn is_device_component(name: &std::ffi::OsStr) -> bool {
    if name.encode_wide().any(|unit| unit == 0 || unit == b':' as u16) {
        return true;
    }
    let display = name.to_string_lossy();
    let stem = display.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| matches!(number, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{b9}" | "\u{b2}" | "\u{b3}"))
}

fn is_local_pdf(path: &Path) -> bool {
    use std::path::Component;
    // Do not hand an IPC sender a device, stream, or remote UNC-open primitive.
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    )
        && path.is_absolute()
        && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        && !path.components().any(|c| matches!(c, Component::Normal(name) if is_device_component(name)))
}

fn encode(files: &[PathBuf]) -> Result<Vec<u8>> {
    if files.len() > MAX_PENDING {
        return Err(Error::new(windows::core::HRESULT(0x8007_0057_u32 as i32), tr!(
            "Troppi file PDF da aprire in una sola volta.",
            "Too many PDF files to open at once."
        )));
    }
    let mut bytes = Vec::new();
    for file in files {
        let absolute = std::path::absolute(file).map_err(Error::from)?;
        if !is_local_pdf(&absolute) {
            return Err(Error::new(windows::core::HRESULT(0x8007_0057_u32 as i32), tr!(
                "Da un’altra istanza si possono aprire solo percorsi locali di file PDF.",
                "Only local PDF paths can be opened from another instance."
            )));
        }
        for word in absolute.as_os_str().encode_wide().chain([0]) {
            if bytes.len() == MAX_PAYLOAD {
                return Err(Error::new(windows::core::HRESULT(0x8007_0057_u32 as i32), tr!(
                    "L’elenco dei percorsi PDF è troppo lungo.",
                    "The list of PDF paths is too long."
                )));
            }
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    if bytes.len() > MAX_PAYLOAD || bytes.len() % 2 != 0 {
        return None;
    }
    let mut files = Vec::new();
    let mut path = Vec::new();
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit != 0 {
            path.push(unit);
            continue;
        }
        if path.is_empty() || files.len() == MAX_PENDING {
            return None;
        }
        let file = PathBuf::from(OsString::from_wide(&path));
        if !is_local_pdf(&file) {
            return None;
        }
        files.push(file);
        path.clear();
    }
    path.is_empty().then_some(files)
}

pub(crate) fn primary_or_forward(files: &[PathBuf]) -> Result<Option<Primary>> {
    let mutex_name = wide(&format!(r"Local\{}", namespace()));
    let mutex = unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr()))? };
    let class = class_name();
    let deadline = Instant::now() + Duration::from_secs(15);
    let result = loop {
        // Whichever launcher acquires first gets to create the splash and reader. If
        // it exits during startup, the contender can take over instead of losing files.
        match unsafe { WaitForSingleObject(mutex, 0) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => return Ok(Some(Primary(mutex))),
            WAIT_FAILED => break Err(Error::from_thread()),
            _ => {}
        }
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) } {
            break forward(hwnd, files).map(|()| None);
        }
        if Instant::now() >= deadline {
            break Err(unresponsive());
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    unsafe { let _ = CloseHandle(mutex); }
    result
}

fn unresponsive() -> Error {
    Error::new(windows::core::HRESULT(0x8007_05B4_u32 as i32), tr!(
        "L’istanza di ScoreDraw già aperta non risponde. Riprova tra poco.",
        "The open ScoreDraw instance is not responding. Please try again."
    ))
}

fn forward(hwnd: HWND, files: &[PathBuf]) -> Result<()> {
    let mut bytes = encode(files)?;
    let transfer = COPYDATASTRUCT {
        dwData: OPEN_PDFS_V1,
        cbData: bytes.len() as u32,
        lpData: bytes.as_mut_ptr().cast(),
    };
    let mut ack = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd, WM_COPYDATA, WPARAM(0), LPARAM((&raw const transfer) as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT, 8_000, Some(&mut ack),
        )
    };
    if sent.0 == 0 || ack != 1 {
        return Err(unresponsive());
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

pub(crate) fn receive(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    // WM_COPYDATA marshals the buffer into the receiving process. Copy/decode it
    // before returning; do not retain user-provided pointers in the queue.
    let Some(transfer) = (unsafe { (lparam.0 as *const COPYDATASTRUCT).as_ref() }) else {
        return LRESULT(0);
    };
    let len = transfer.cbData as usize;
    if transfer.dwData != OPEN_PDFS_V1 || len > MAX_PAYLOAD || (len > 0 && transfer.lpData.is_null()) {
        return LRESULT(0);
    }
    let bytes = if len == 0 { &[][..] } else {
        unsafe { std::slice::from_raw_parts(transfer.lpData.cast(), len) }
    };
    let Some(files) = decode(bytes) else { return LRESULT(0); };
    PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        if pending.len() + files.len() > MAX_PENDING {
            return LRESULT(0);
        }
        if files.is_empty() {
            return LRESULT(1);
        }
        if unsafe { PostMessageW(Some(hwnd), OPEN_FORWARDED, WPARAM(0), LPARAM(0)) }.is_err() {
            return LRESULT(0);
        }
        pending.extend(files);
        LRESULT(1)
    })
}

pub(crate) fn take_pending() -> Vec<PathBuf> {
    PENDING.with(|paths| std::mem::take(&mut *paths.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_absolute_unicode_pdf_paths() {
        let files = vec![PathBuf::from(r"C:\Partiture\È già notte.PDF"), PathBuf::from(r"F:\Scores\二.pdf")];
        assert_eq!(decode(&encode(&files).unwrap()), Some(files));
        assert_eq!(decode(&[]), Some(Vec::new()));
    }

    #[test]
    fn rejects_invalid_transfers() {
        for path in [r"relative.pdf", r"\\server\share\remote.pdf", r"\\.\C:\file.pdf", r"C:\file.pdf:stream.pdf", r"C:\other.txt", r"C:\NUL.pdf", r"C:\COM1\foo.pdf"] {
            let bytes: Vec<u8> = path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            assert!(decode(&bytes).is_none());
        }
        assert!(decode(&[0x41]).is_none());
        assert!(decode(&[0x41, 0]).is_none());
        assert!(decode(&[0, 0]).is_none());
        assert!(decode(&vec![0; MAX_PAYLOAD + 2]).is_none());
    }
}
