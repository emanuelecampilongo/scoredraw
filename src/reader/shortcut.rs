use std::{io, os::windows::ffi::OsStringExt, path::{Path, PathBuf}, ptr::null_mut};
use windows::Win32::{
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IBindCtx, IPersistFile, STGM_READ},
    UI::Shell::{Common::ITEMIDLIST, FOLDERID_Desktop, ILIsEqual, IShellLinkW, KNOWN_FOLDER_FLAG,
        SHGetKnownFolderPath, SHParseDisplayName, ShellLink},
};
use windows::core::{HSTRING, Interface, Result, w};

struct ItemId(*mut ITEMIDLIST);

impl Drop for ItemId {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

pub(super) fn create() -> Result<PathBuf> {
    let target = if let Some(app_id) = super::association::package_app_id() {
        HSTRING::from(format!(r"shell:AppsFolder\{app_id}"))
    } else {
        let exe = std::env::current_exe()?;
        HSTRING::from(exe.as_os_str())
    };
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None)?;
        let desktop = PathBuf::from(std::ffi::OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        save_shortcut(&desktop, &target)
    }
}

fn save_shortcut(desktop: &Path, target: &HSTRING) -> Result<PathBuf> {
    unsafe {
        let mut item = ItemId(null_mut());
        SHParseDisplayName(target, None::<&IBindCtx>, &mut item.0, 0, None)?;

        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetIDList(item.0)?;
        link.SetDescription(w!("ScoreDraw"))?;
        let file: IPersistFile = link.cast()?;
        for index in 1..=99 {
            let name = if index == 1 { String::from("ScoreDraw.lnk") } else { format!("ScoreDraw ({index}).lnk") };
            let path = desktop.join(name);
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(placeholder) => {
                    drop(placeholder);
                    if let Err(error) = file.Save(&HSTRING::from(path.as_os_str()), false) {
                        let _ = std::fs::remove_file(&path);
                        return Err(error);
                    }
                    return Ok(path);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    let existing: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                    let existing_file: IPersistFile = existing.cast()?;
                    if existing_file.Load(&HSTRING::from(path.as_os_str()), STGM_READ).is_ok()
                        && let Ok(id) = existing.GetIDList()
                        && !id.is_null()
                    {
                        let id = ItemId(id);
                        if ILIsEqual(id.0, item.0).as_bool() {
                            return Ok(path);
                        }
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    #[test]
    fn shortcut_preserves_an_existing_file_and_reuses_the_matching_link() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        struct Com;
        impl Drop for Com {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        let _com = Com;
        let scratch = crate::data::Scratch::new();
        let existing = scratch.0.join("ScoreDraw.lnk");
        std::fs::write(&existing, b"existing").unwrap();
        let exe = std::env::current_exe().unwrap();
        let target = HSTRING::from(exe.as_os_str());
        let first = save_shortcut(&scratch.0, &target).unwrap();
        assert_eq!(first, scratch.0.join("ScoreDraw (2).lnk"));
        assert_eq!(save_shortcut(&scratch.0, &target).unwrap(), first);
        assert_eq!(std::fs::read(existing).unwrap(), b"existing");
    }
}
