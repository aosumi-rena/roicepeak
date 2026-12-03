use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::Cell,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
};
use windows::Win32::{
    Foundation::{E_POINTER, HWND, POINTL},
    System::{
        Com::{CoTaskMemFree, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL},
        Ole::{
            CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE, IDropTarget,
            IDropTarget_Impl, MK_ALT, OleInitialize, OleUninitialize, RegisterDragDrop,
            ReleaseStgMedium, RevokeDragDrop,
        },
        SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{
        DragQueryFileW, HDROP, IShellItemArray, SHCreateShellItemArrayFromDataObject,
        SIGDN_FILESYSPATH,
    },
};
use windows_core::{Ref, Result, implement};

pub struct ProjectDrops {
    hwnd: HWND,
    paths: Receiver<PathBuf>,
}

impl ProjectDrops {
    pub fn register(
        window: &impl HasWindowHandle,
        accepts: fn(&Path) -> bool,
        wake: impl Fn() + 'static,
    ) -> std::result::Result<Self, String> {
        let handle = window.window_handle().map_err(|error| error.to_string())?;
        let RawWindowHandle::Win32(window) = handle.as_raw() else {
            return Err("Missing Win32 window for project drops".into());
        };
        let hwnd = HWND(window.hwnd.get() as _);
        let (send, paths) = mpsc::channel();
        let target: IDropTarget = ProjectTarget {
            accepts,
            send,
            wake: Box::new(wake),
            allowed: Cell::new(DROPEFFECT_NONE),
        }
        .into();
        unsafe {
            OleInitialize(None).map_err(|error| error.to_string())?;
            if let Err(error) = RegisterDragDrop(hwnd, &target) {
                OleUninitialize();
                return Err(error.to_string());
            }
        }
        Ok(Self { hwnd, paths })
    }

    pub fn next_path(&self) -> Option<PathBuf> {
        self.paths.try_recv().ok()
    }
}

impl Drop for ProjectDrops {
    fn drop(&mut self) {
        unsafe {
            let _ = RevokeDragDrop(self.hwnd);
            OleUninitialize();
        }
    }
}

#[implement(IDropTarget, Agile = false)]
struct ProjectTarget {
    accepts: fn(&Path) -> bool,
    send: Sender<PathBuf>,
    wake: Box<dyn Fn()>,
    allowed: Cell<DROPEFFECT>,
}

fn project_path(data: Ref<'_, IDataObject>, accepts: fn(&Path) -> bool) -> Option<PathBuf> {
    let data = data.as_ref()?;
    let shell: Result<IShellItemArray> = unsafe { SHCreateShellItemArrayFromDataObject(data) };
    let path = match shell {
        Ok(items) => unsafe {
            if items.GetCount().ok()? != 1 {
                return None;
            }
            let name = items
                .GetItemAt(0)
                .ok()?
                .GetDisplayName(SIGDN_FILESYSPATH)
                .ok()?;
            if name.is_null() {
                return None;
            }
            let path = OsString::from_wide(name.as_wide());
            CoTaskMemFree(Some(name.as_ptr().cast()));
            PathBuf::from(path)
        },
        Err(_) => file_drop(data)?,
    };
    accepts(&path).then_some(path)
}

fn file_drop(data: &IDataObject) -> Option<PathBuf> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    };
    unsafe {
        let mut medium = data.GetData(&format).ok()?;
        let path = (|| {
            if medium.tymed != format.tymed {
                return None;
            }
            let drop = HDROP(medium.u.hGlobal.0);
            if drop.0.is_null() || DragQueryFileW(drop, u32::MAX, None) != 1 {
                return None;
            }
            let len = DragQueryFileW(drop, 0, None);
            if !(1..=32767).contains(&len) {
                return None;
            }
            let mut path = vec![0u16; len as usize + 1];
            (DragQueryFileW(drop, 0, Some(&mut path)) == len)
                .then(|| PathBuf::from(OsString::from_wide(&path[..len as usize])))
        })();
        ReleaseStgMedium(&mut medium);
        path
    }
}

fn selected(allowed: DROPEFFECT, keys: MODIFIERKEYS_FLAGS) -> DROPEFFECT {
    let link = allowed.contains(DROPEFFECT_LINK);
    if link && (keys.0 & MK_ALT != 0 || keys.contains(MK_CONTROL | MK_SHIFT)) {
        DROPEFFECT_LINK
    } else if allowed.contains(DROPEFFECT_COPY) {
        DROPEFFECT_COPY
    } else if link {
        DROPEFFECT_LINK
    } else {
        DROPEFFECT_NONE
    }
}

impl IDropTarget_Impl for ProjectTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
        let allowed = if project_path(data, self.accepts).is_some() {
            *effect
        } else {
            DROPEFFECT_NONE
        };
        self.allowed.set(allowed);
        *effect = selected(allowed, keys);
        Ok(())
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
        *effect = selected(self.allowed.get() & *effect, keys);
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.allowed.set(DROPEFFECT_NONE);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
        let action = selected(self.allowed.replace(DROPEFFECT_NONE) & *effect, keys);
        *effect = DROPEFFECT_NONE;
        if action != DROPEFFECT_NONE
            && let Some(path) = project_path(data, self.accepts)
            && self.send.send(path).is_ok()
        {
            *effect = action;
            (self.wake)();
        }
        Ok(())
    }
}
