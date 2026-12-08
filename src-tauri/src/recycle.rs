//! Moving a file to the Recycle Bin, never deleting it permanently.
//!
//! Each file is moved by its own shell file operation (`IFileOperation`) that asks for
//! recycling and shows no window. A progress sink watches it: when the shell is about to
//! delete the file permanently instead (a drive with no Recycle Bin, a file too large for
//! it, or recycling turned off for the drive), the sink refuses and the file stays where it
//! is. Only a file the shell reports as recycled, and that is gone from its folder, counts.

use std::path::{Path, PathBuf};

/// Why a file was not moved to the Recycle Bin. It is where it was in either case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecycleError {
    /// Windows would have deleted it permanently, as its drive has no Recycle Bin or the
    /// file doesn't fit, so it was left in place.
    NoRecycleBin,
    /// The shell could not move it, for example because it is open in another program.
    Failed,
}

/// Moves the file at `path` to the Recycle Bin, showing no window, and only that file: not
/// the folder of a web page's pictures that Windows otherwise moves with the page. Returns
/// where it is in the Recycle Bin, when Windows says.
///
/// The shell's file operations need a single-threaded COM apartment, which a thread already
/// in another kind can't enter, so each move runs on a thread of its own made for it.
#[cfg(windows)]
pub(crate) fn to_recycle_bin(path: &Path) -> Result<Option<PathBuf>, RecycleError> {
    let path = path.to_path_buf();
    std::thread::spawn(move || com::recycle(&path))
        .join()
        .unwrap_or(Err(RecycleError::Failed))
}

#[cfg(not(windows))]
pub(crate) fn to_recycle_bin(_path: &Path) -> Result<Option<PathBuf>, RecycleError> {
    Err(RecycleError::Failed)
}

/// Puts a file moved to the Recycle Bin back at `original`, as Restore does, if nothing has
/// taken its place: the item comes back, and its record in the Recycle Bin (`$I…`, beside the
/// item's `$R…` name) goes. Whether it is back.
#[cfg(windows)]
pub(crate) fn put_back(recycled: &Path, original: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(recycled), wide(original));
    // SAFETY: both are NUL-terminated and outlive the call. Without
    // MOVEFILE_REPLACE_EXISTING, a file now at `original` is never replaced.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return false;
    }
    if let Some(name) = recycled.file_name().and_then(|name| name.to_str())
        && let Some(rest) = name.strip_prefix("$R")
    {
        // The record of an item no longer there; Windows would show it as a ghost.
        let _ = std::fs::remove_file(recycled.with_file_name(format!("$I{rest}")));
    }
    true
}

#[cfg(not(windows))]
pub(crate) fn put_back(_recycled: &Path, _original: &Path) -> bool {
    false
}

#[cfg(windows)]
mod com {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOFX_RECYCLEONDELETE, FileOperation,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

    use super::RecycleError;

    const S_OK: HRESULT = 0;
    const S_FALSE: HRESULT = 1;
    const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
    const E_ABORT: HRESULT = 0x8000_4004_u32 as i32;
    const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
    const IID_IFILEOPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
    const IID_IFILEOPERATIONPROGRESSSINK: GUID =
        GUID::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);
    const IID_ISHELLITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

    type This = *mut c_void;

    #[repr(C)]
    struct UnknownVtbl {
        query_interface: unsafe extern "system" fn(This, *const GUID, *mut This) -> HRESULT,
        add_ref: unsafe extern "system" fn(This) -> u32,
        release: unsafe extern "system" fn(This) -> u32,
    }

    /// `IFileOperation`, in declaration order. Methods not called here are placeholders.
    #[repr(C)]
    struct FileOperationVtbl {
        _unknown: UnknownVtbl,
        advise: unsafe extern "system" fn(This, This, *mut u32) -> HRESULT,
        unadvise: unsafe extern "system" fn(This, u32) -> HRESULT,
        set_operation_flags: unsafe extern "system" fn(This, u32) -> HRESULT,
        _set_progress_message: usize,
        _set_progress_dialog: usize,
        _set_properties: usize,
        _set_owner_window: usize,
        _apply_properties_to_item: usize,
        _apply_properties_to_items: usize,
        _rename_item: usize,
        _rename_items: usize,
        _move_item: usize,
        _move_items: usize,
        _copy_item: usize,
        _copy_items: usize,
        delete_item: unsafe extern "system" fn(This, This, This) -> HRESULT,
        _delete_items: usize,
        _new_item: usize,
        perform_operations: unsafe extern "system" fn(This) -> HRESULT,
        get_any_operations_aborted: unsafe extern "system" fn(This, *mut i32) -> HRESULT,
    }

    /// `IShellItem`, in declaration order.
    #[repr(C)]
    struct ShellItemVtbl {
        _unknown: UnknownVtbl,
        _bind_to_handler: usize,
        _get_parent: usize,
        get_display_name: unsafe extern "system" fn(This, i32, *mut PWSTR) -> HRESULT,
        _get_attributes: usize,
        _compare: usize,
    }

    /// `IFileOperationProgressSink`, in declaration order, every method with its own
    /// parameters.
    #[repr(C)]
    struct SinkVtbl {
        unknown: UnknownVtbl,
        start_operations: unsafe extern "system" fn(This) -> HRESULT,
        finish_operations: unsafe extern "system" fn(This, HRESULT) -> HRESULT,
        pre_rename_item: unsafe extern "system" fn(This, u32, This, PCWSTR) -> HRESULT,
        post_rename_item:
            unsafe extern "system" fn(This, u32, This, PCWSTR, HRESULT, This) -> HRESULT,
        pre_move_item: unsafe extern "system" fn(This, u32, This, This, PCWSTR) -> HRESULT,
        post_move_item:
            unsafe extern "system" fn(This, u32, This, This, PCWSTR, HRESULT, This) -> HRESULT,
        pre_copy_item: unsafe extern "system" fn(This, u32, This, This, PCWSTR) -> HRESULT,
        post_copy_item:
            unsafe extern "system" fn(This, u32, This, This, PCWSTR, HRESULT, This) -> HRESULT,
        pre_delete_item: unsafe extern "system" fn(This, u32, This) -> HRESULT,
        post_delete_item: unsafe extern "system" fn(This, u32, This, HRESULT, This) -> HRESULT,
        pre_new_item: unsafe extern "system" fn(This, u32, This, PCWSTR) -> HRESULT,
        post_new_item: unsafe extern "system" fn(
            This,
            u32,
            This,
            PCWSTR,
            PCWSTR,
            u32,
            HRESULT,
            This,
        ) -> HRESULT,
        update_progress: unsafe extern "system" fn(This, u32, u32) -> HRESULT,
        reset_timer: unsafe extern "system" fn(This) -> HRESULT,
        pause_timer: unsafe extern "system" fn(This) -> HRESULT,
        resume_timer: unsafe extern "system" fn(This) -> HRESULT,
    }

    /// The progress sink: refuses any delete that would not recycle, and keeps the item the
    /// shell reports in the Recycle Bin.
    #[repr(C)]
    struct Sink {
        vtbl: *const SinkVtbl,
        refs: AtomicU32,
        /// A permanent delete was about to happen, and was refused.
        refused: AtomicBool,
        /// The recycled item, held, as the shell reported it after the move.
        recycled: AtomicPtr<c_void>,
    }

    /// Whether the shell may go ahead with a delete it describes with `flags`: only one
    /// that will recycle.
    pub(super) fn recycles(flags: u32) -> bool {
        flags & TSF_DELETE_RECYCLE_IF_POSSIBLE as u32 != 0
    }

    unsafe extern "system" fn sink_query(this: This, iid: *const GUID, out: *mut This) -> HRESULT {
        // SAFETY: COM passes a valid IID and out pointer.
        let iid = unsafe { &*iid };
        let known = [IID_IUNKNOWN, IID_IFILEOPERATIONPROGRESSSINK];
        if known.iter().any(|id| same(id, iid)) {
            // SAFETY: `this` is a live `Sink`.
            unsafe {
                sink_add_ref(this);
                *out = this;
            }
            S_OK
        } else {
            // SAFETY: as above.
            unsafe { *out = null_mut() };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn sink_add_ref(this: This) -> u32 {
        // SAFETY: `this` is a live `Sink`.
        unsafe { &*(this as *const Sink) }
            .refs
            .fetch_add(1, Ordering::AcqRel)
            + 1
    }

    unsafe extern "system" fn sink_release(this: This) -> u32 {
        // SAFETY: `this` is a live `Sink`, made by `Box::into_raw` in `Sink::new`.
        let left = unsafe { &*(this as *const Sink) }
            .refs
            .fetch_sub(1, Ordering::AcqRel)
            - 1;
        if left == 0 {
            // SAFETY: the last reference is gone, so nothing else uses it.
            let sink = unsafe { Box::from_raw(this as *mut Sink) };
            release(sink.recycled.swap(null_mut(), Ordering::AcqRel));
        }
        left
    }

    unsafe extern "system" fn pre_delete(this: This, flags: u32, _item: This) -> HRESULT {
        if recycles(flags) {
            S_OK
        } else {
            // SAFETY: `this` is a live `Sink`.
            unsafe { &*(this as *const Sink) }
                .refused
                .store(true, Ordering::Release);
            E_ABORT
        }
    }

    unsafe extern "system" fn post_delete(
        this: This,
        _flags: u32,
        _item: This,
        result: HRESULT,
        created: This,
    ) -> HRESULT {
        if result >= 0 && !created.is_null() {
            // SAFETY: `created` is a live shell item; it is held until the sink goes.
            unsafe { add_ref(created) };
            // SAFETY: `this` is a live `Sink`.
            let old = unsafe { &*(this as *const Sink) }
                .recycled
                .swap(created, Ordering::AcqRel);
            release(old);
        }
        S_OK
    }

    unsafe extern "system" fn ok0(_: This) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn ok_hr(_: This, _: HRESULT) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn ok_rename(_: This, _: u32, _: This, _: PCWSTR) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn ok_post_rename(
        _: This,
        _: u32,
        _: This,
        _: PCWSTR,
        _: HRESULT,
        _: This,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn ok_pre_move(_: This, _: u32, _: This, _: This, _: PCWSTR) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn ok_post_move(
        _: This,
        _: u32,
        _: This,
        _: This,
        _: PCWSTR,
        _: HRESULT,
        _: This,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn ok_post_new(
        _: This,
        _: u32,
        _: This,
        _: PCWSTR,
        _: PCWSTR,
        _: u32,
        _: HRESULT,
        _: This,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn ok_progress(_: This, _: u32, _: u32) -> HRESULT {
        S_OK
    }

    static SINK_VTBL: SinkVtbl = SinkVtbl {
        unknown: UnknownVtbl {
            query_interface: sink_query,
            add_ref: sink_add_ref,
            release: sink_release,
        },
        start_operations: ok0,
        finish_operations: ok_hr,
        pre_rename_item: ok_rename,
        post_rename_item: ok_post_rename,
        pre_move_item: ok_pre_move,
        post_move_item: ok_post_move,
        pre_copy_item: ok_pre_move,
        post_copy_item: ok_post_move,
        pre_delete_item: pre_delete,
        post_delete_item: post_delete,
        pre_new_item: ok_rename,
        post_new_item: ok_post_new,
        update_progress: ok_progress,
        reset_timer: ok0,
        pause_timer: ok0,
        resume_timer: ok0,
    };

    fn same(a: &GUID, b: &GUID) -> bool {
        (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
    }

    /// # Safety
    /// `object` is a live COM object.
    unsafe fn add_ref(object: This) {
        // SAFETY: every COM object starts with a pointer to a table that starts with IUnknown.
        unsafe { ((**(object as *const *const UnknownVtbl)).add_ref)(object) };
    }

    /// Releases `object` if there is one.
    fn release(object: This) {
        if !object.is_null() {
            // SAFETY: as in `add_ref`; `object` holds a reference this code owns.
            unsafe { ((**(object as *const *const UnknownVtbl)).release)(object) };
        }
    }

    /// A COM reference, released when dropped.
    struct Held(This);

    impl Drop for Held {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    /// A single-threaded COM apartment on this thread for as long as it lives.
    struct Apartment;

    impl Apartment {
        /// `None` if this thread can't be in one, such as a thread already in another kind.
        fn enter() -> Option<Self> {
            // SAFETY: no reserved pointer.
            let result =
                unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            // Made only on success, so a refusal is never undone by `drop`.
            (result == S_OK || result == S_FALSE).then(|| Self)
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: matches a successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    fn shell_item(path: &Path) -> Result<Held, RecycleError> {
        let name = wide(path);
        let mut item = null_mut();
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let result = unsafe {
            SHCreateItemFromParsingName(name.as_ptr(), null_mut(), &IID_ISHELLITEM, &mut item)
        };
        if result < 0 || item.is_null() {
            return Err(RecycleError::Failed);
        }
        Ok(Held(item))
    }

    fn file_operation() -> Result<Held, RecycleError> {
        let mut operation = null_mut();
        // SAFETY: valid class and interface IDs and out pointer.
        let result = unsafe {
            CoCreateInstance(
                &FileOperation,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IFILEOPERATION,
                &mut operation,
            )
        };
        if result < 0 || operation.is_null() {
            return Err(RecycleError::Failed);
        }
        Ok(Held(operation))
    }

    fn vtbl(operation: &Held) -> &FileOperationVtbl {
        // SAFETY: `operation` holds an `IFileOperation`.
        unsafe { &**(operation.0 as *const *const FileOperationVtbl) }
    }

    /// Moves `path` to the Recycle Bin, and says where it is there.
    pub(super) fn recycle(path: &Path) -> Result<Option<PathBuf>, RecycleError> {
        recycle_then(path, || ())
    }

    /// As [`recycle`], calling `after_move` as soon as the shell is done.
    pub(super) fn recycle_then(
        path: &Path,
        after_move: impl FnOnce(),
    ) -> Result<Option<PathBuf>, RecycleError> {
        let Some(_apartment) = Apartment::enter() else {
            return Err(RecycleError::Failed);
        };
        let operation = file_operation()?;
        let table = vtbl(&operation);
        let sink = Box::into_raw(Box::new(Sink {
            vtbl: &SINK_VTBL,
            refs: AtomicU32::new(1),
            refused: AtomicBool::new(false),
            recycled: AtomicPtr::new(null_mut()),
        })) as This;
        let sink = Held(sink);
        // SAFETY: `operation` is live, and every argument is valid for the call.
        let performed = unsafe {
            if (table.set_operation_flags)(
                operation.0,
                FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_NO_CONNECTED_ELEMENTS,
            ) < 0
            {
                return Err(RecycleError::Failed);
            }
            let item = shell_item(path)?;
            let mut cookie = 0;
            if (table.advise)(operation.0, sink.0, &mut cookie) < 0 {
                return Err(RecycleError::Failed);
            }
            let queued = (table.delete_item)(operation.0, item.0, null_mut());
            let performed = if queued < 0 {
                queued
            } else {
                (table.perform_operations)(operation.0)
            };
            (table.unadvise)(operation.0, cookie);
            performed
        };
        after_move();
        // SAFETY: `sink.0` is the `Sink` made above, still held.
        let state = unsafe { &*(sink.0 as *const Sink) };
        if state.refused.load(Ordering::Acquire) {
            return Err(RecycleError::NoRecycleBin);
        }
        let mut aborted = 0;
        // SAFETY: `operation` is live.
        let asked = unsafe { (table.get_any_operations_aborted)(operation.0, &mut aborted) };
        let recycled = state.recycled.load(Ordering::Acquire);
        if performed < 0 || asked < 0 || aborted != 0 || recycled.is_null() {
            return Err(RecycleError::Failed);
        }
        // The shell has said the file is in the Recycle Bin, so whatever is at its old path
        // now is another file. A place that holds nothing (the Recycle Bin emptied since)
        // can't be checked.
        Ok(display_path(recycled).filter(|at| std::fs::symlink_metadata(at).is_ok()))
    }

    /// Where a shell item is on disk.
    fn display_path(item: This) -> Option<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        // SAFETY: `item` is a live `IShellItem`.
        let table = unsafe { &**(item as *const *const ShellItemVtbl) };
        let mut name: PWSTR = null_mut();
        // SAFETY: as above, with a valid out pointer.
        if unsafe { (table.get_display_name)(item, SIGDN_FILESYSPATH, &mut name) } < 0
            || name.is_null()
        {
            return None;
        }
        // SAFETY: the shell returns a NUL-terminated string, freed below.
        let path = unsafe {
            let length = (0..).take_while(|&i| *name.add(i) != 0).count();
            std::ffi::OsString::from_wide(std::slice::from_raw_parts(name, length))
        };
        // SAFETY: allocated by the shell with the COM allocator.
        unsafe { CoTaskMemFree(name as *const c_void) };
        Some(PathBuf::from(path))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::System::Com::COINIT_MULTITHREADED;

        /// A thread already in a multithreaded apartment can't enter a single-threaded one,
        /// and the refusal leaves its apartment as it was.
        #[test]
        fn a_refused_apartment_leaves_the_thread_as_it_was() {
            std::thread::spawn(|| {
                // SAFETY: no reserved pointer; undone below on this thread.
                let first =
                    unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
                assert_eq!(first, S_OK);
                assert!(Apartment::enter().is_none());
                // Still initialised once: a second call only counts again.
                // SAFETY: as above.
                let again =
                    unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
                assert_eq!(again, S_FALSE);
                // SAFETY: one for each successful call above.
                unsafe {
                    CoUninitialize();
                    CoUninitialize();
                }
            })
            .join()
            .unwrap();
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("convertit-recycle-{name}-{unique}"));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_a_delete_that_recycles_may_go_ahead() {
        assert!(com::recycles(0x80));
        assert!(com::recycles(0x80 | 0x1));
        assert!(!com::recycles(0));
        assert!(!com::recycles(0x1 | 0x40));
    }

    /// A file moved to the Recycle Bin is gone from its folder, is in the Recycle Bin with
    /// its content, and can be put back. The test puts it back itself, so the Recycle Bin
    /// is left as it was.
    #[test]
    fn a_file_goes_to_the_recycle_bin_and_can_be_put_back() {
        let tmp = TempDir::new("put-back");
        let file = tmp.0.join("copy.txt");
        fs::write(&file, "the same content").unwrap();
        let recycled = to_recycle_bin(&file)
            .unwrap()
            .expect("the shell names the recycled item");
        assert!(!file.exists());
        assert!(
            recycled
                .components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case("$Recycle.Bin")),
            "{recycled:?}"
        );
        assert_eq!(fs::read_to_string(&recycled).unwrap(), "the same content");
        let name = recycled
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replacen("$R", "$I", 1);
        let record = recycled.with_file_name(name);
        assert!(record.exists(), "{record:?}");
        // A file now in its place is never replaced.
        fs::write(&file, "another file").unwrap();
        assert!(!put_back(&recycled, &file));
        assert_eq!(fs::read_to_string(&file).unwrap(), "another file");
        fs::remove_file(&file).unwrap();
        assert!(put_back(&recycled, &file));
        assert!(!recycled.exists() && !record.exists());
        assert_eq!(fs::read_to_string(&file).unwrap(), "the same content");
    }

    /// A file made at the old path just after the move doesn't hide where the moved file went.
    #[test]
    fn a_file_made_in_its_place_after_the_move_does_not_hide_it() {
        let tmp = TempDir::new("remade");
        let file = tmp.0.join("copy.txt");
        fs::write(&file, "the same content").unwrap();
        let path = file.clone();
        let result = std::thread::spawn(move || {
            com::recycle_then(&path, || fs::write(&path, "a new file").unwrap())
        })
        .join()
        .unwrap();
        let recycled = result.unwrap().expect("the shell names the recycled item");
        assert_eq!(fs::read_to_string(&recycled).unwrap(), "the same content");
        assert_eq!(fs::read_to_string(&file).unwrap(), "a new file");
        assert!(!put_back(&recycled, &file));
        fs::remove_file(&file).unwrap();
        assert!(put_back(&recycled, &file));
        assert_eq!(fs::read_to_string(&file).unwrap(), "the same content");
    }

    /// A web page's pictures folder, which Windows otherwise moves with the page, stays.
    #[test]
    fn only_the_file_itself_goes_to_the_recycle_bin() {
        let tmp = TempDir::new("connected");
        let page = tmp.0.join("b.html");
        fs::write(&page, "<p>same</p>").unwrap();
        fs::create_dir(tmp.0.join("b_files")).unwrap();
        fs::write(tmp.0.join("b_files").join("unique.txt"), "only here").unwrap();
        let recycled = to_recycle_bin(&page).unwrap().unwrap();
        let kept = fs::read_to_string(tmp.0.join("b_files").join("unique.txt"));
        assert!(put_back(&recycled, &page));
        assert_eq!(kept.unwrap(), "only here");
    }

    /// On a drive with no Recycle Bin, here a folder given a drive letter with `subst`,
    /// Windows would delete permanently: the file is left in place instead.
    #[test]
    fn a_file_that_would_be_deleted_permanently_is_left_in_place() {
        let tmp = TempDir::new("no-bin");
        let file = tmp.0.join("copy.txt");
        fs::write(&file, "keep me").unwrap();
        let drive = free_drive_letter();
        let status = Command::new("subst")
            .arg(format!("{drive}:"))
            .arg(&tmp.0)
            .status()
            .unwrap();
        assert!(status.success());
        let result = to_recycle_bin(Path::new(&format!(r"{drive}:\copy.txt")));
        let _ = Command::new("subst")
            .arg(format!("{drive}:"))
            .arg("/d")
            .status();
        assert_eq!(result, Err(RecycleError::NoRecycleBin));
        assert_eq!(fs::read_to_string(&file).unwrap(), "keep me");
    }

    fn free_drive_letter() -> char {
        ('G'..='Y')
            .rev()
            .find(|letter| !Path::new(&format!(r"{letter}:\")).exists())
            .expect("a free drive letter")
    }

    /// A thread already in a multithreaded COM apartment, as a worker may be, can still move a
    /// file: the move runs on a thread of its own.
    #[test]
    fn a_file_is_moved_from_a_thread_in_another_kind_of_apartment() {
        use windows_sys::Win32::System::Com::{
            COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
        };
        let tmp = TempDir::new("mta");
        let file = tmp.0.join("copy.txt");
        fs::write(&file, "from a worker").unwrap();
        let moved = std::thread::spawn({
            let file = file.clone();
            move || {
                // SAFETY: no reserved pointer; undone below on this thread.
                assert_eq!(
                    unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) },
                    0
                );
                let moved = to_recycle_bin(&file);
                // SAFETY: matches the call above.
                unsafe { CoUninitialize() };
                moved
            }
        })
        .join()
        .unwrap();
        let recycled = moved.unwrap().unwrap();
        assert!(put_back(&recycled, &file));
        assert_eq!(fs::read_to_string(&file).unwrap(), "from a worker");
    }
}
