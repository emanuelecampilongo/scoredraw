use crate::audio::Sound;
use crate::data::{self, ReadingPosition, ScoreEntry};
use crate::canvas::{self, Canvas, TextStyle};
use crate::data::{StartupBehavior, Favorites, ResumeSession, ScoreFile, Settings, Store};
use crate::icons::{self, Glyph};
use crate::ink::{Ink, InkArea, LayerVersion, MOUSE, SAVE_RESULT, SaveStatus, Saver, Tool};
use crate::overlay::{self, Event, Overlay, Sheet};
use crate::pdf::Frame;
use crate::pdf_edit::{self, Bookmarks};
use crate::radial::{Command, Radial};
use crate::render_queue::{self, PageKey, Request, Response, ScoreInfo};
use crate::view::{Motion, PageWheel, Touch, View};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, SetThreadExecutionState};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_CONTROL,
};
use windows::Win32::UI::Input::Pointer::{
    GetPointerFrameInfo, GetPointerInfo, GetPointerType, POINTER_FLAG_INCONTACT, POINTER_INFO,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT,
    FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

pub(crate) const BACKGROUND: COLORREF = COLORREF(0x181e1b);
pub(crate) const PANEL: COLORREF = COLORREF(0x232c27);
pub(crate) const TEXT: COLORREF = COLORREF(0xeaf4f2);
pub(crate) const DISABLED_TEXT: COLORREF = COLORREF(0x5a685b); // #5B685A
pub(crate) const MUTED: COLORREF = COLORREF(0xb5c5be);
pub(crate) const ACCENT: COLORREF = COLORREF(0x90cdba);
pub(crate) const SURFACE: COLORREF = COLORREF(0x333e36);
const MENU_BORDER: COLORREF = COLORREF(0x4c5b4b);
pub(crate) const ALERT: COLORREF = COLORREF(0x9abffb);
const RESIZE_TIMER: usize = 1;
const RADIAL_TIMER: usize = 2;
const AUDIO_TIMER: usize = 3;
const TOAST_TIMER: usize = 4;
const UTILITIES_TIMER: usize = 5;
const UTILITIES_IDLE: Duration = Duration::from_millis(5600);
const PICK_PDF: u32 = WM_APP + 2;
const OPEN_LIBRARY: u32 = WM_APP + 3;
const EDIT_TUNING: u32 = WM_APP + 31;
const OPEN_PREFERENCES: u32 = WM_APP + 4;
const EXPORT_PDF: u32 = WM_APP + 8;
const EDIT_BOOKMARK: u32 = WM_APP + 9;
const PDF_EDIT_RESULT: u32 = WM_APP + 10;
const SHOW_ABOUT: u32 = WM_APP + 12;
const SHOW_EXPORT_REPORT: u32 = WM_APP + 13;
const DEFAULT_PDF: u32 = WM_APP + 14;
const SHOW_FEEDBACK: u32 = WM_APP + 15;
const CHECK_STORE_UPDATE: u32 = WM_APP + 16;
const STORE_UPDATE_AVAILABLE: u32 = WM_APP + 17;
const OPEN_SETTINGS: u32 = WM_APP + 34;
const COPY_NOTICE: u32 = WM_APP + 0x104;

#[repr(usize)]
pub(crate) enum CopyNotice {
    Version = 1,
    Address = 2,
}

pub(crate) fn notify_copy(dialog: HWND, notice: CopyNotice, copied: bool) {
    // Keep focus in the modal and render the confirmation on its owner.
    unsafe {
        if let Ok(owner) = GetWindow(dialog, GW_OWNER) {
            SendMessageW(owner, COPY_NOTICE, Some(WPARAM(notice as usize)),
                Some(LPARAM(isize::from(copied))));
        }
    }
}

const INK_SAVE_TIMER: usize = 9;
const READING_SAVE_TIMER: usize = 10;
const THUMBNAIL_WARMUP_TIMER: usize = 11;
const GRID_LOADING_TIMER: usize = 12;
const PAGE_PREPARE_TIMER: usize = 13;
const BOOKMARK_LOADING_TIMER: usize = 15;
const RENDER_RECOVERY_TIMER: usize = 0x3334;
// These notifications have no payload: their worker stores the result in a
// channel or shared save status before posting to the window. Coalescing
// repeated notifications is safe only for this closed set.
const COMPLETION_MESSAGES: [u32; 6] = [
    render_queue::RENDER_RESULT, SAVE_RESULT, PDF_EDIT_RESULT,
    annotations::RESULT, browse::RESULT, drafts::BATCH_DONE,
];
thread_local! {
    static COMPLETION_RETRIES: RefCell<HashMap<isize, u8>> = RefCell::new(HashMap::new());
}

fn completion_bit(msg: u32) -> Option<u8> {
    COMPLETION_MESSAGES.iter().position(|&value| value == msg).map(|index| 1 << index)
}

fn deferred_completion_pending(hwnd: HWND) -> bool {
    COMPLETION_RETRIES.with(|pending| pending.borrow().contains_key(&(hwnd.0 as isize)))
}

fn defer_completion(hwnd: HWND, msg: u32) -> bool {
    let Some(bit) = completion_bit(msg) else { return false };
    let first = COMPLETION_RETRIES.with(|pending| {
        let mut pending = pending.borrow_mut();
        let mask = pending.entry(hwnd.0 as isize).or_default();
        let first = *mask == 0;
        *mask |= bit;
        first
    });
    if first {
        // A coalesced, recurring timer tolerates a nested modal pump consuming
        // a retry while Reader is still borrowed. The outer loop also polls.
        unsafe { SetTimer(Some(hwnd), RENDER_RECOVERY_TIMER, 30, None) };
    }
    true
}

fn forget_completion(hwnd: HWND, msg: u32) {
    let Some(bit) = completion_bit(msg) else { return };
    let empty = COMPLETION_RETRIES.with(|pending| {
        let mut pending = pending.borrow_mut();
        let key = hwnd.0 as isize;
        if let Some(mask) = pending.get_mut(&key) {
            *mask &= !bit;
            if *mask == 0 {
                pending.remove(&key);
                return true;
            }
        }
        false
    });
    if empty { let _ = unsafe { KillTimer(Some(hwnd), RENDER_RECOVERY_TIMER) }; }
}

fn recover_completions(hwnd: HWND, app: &mut Reader) {
    let mask = COMPLETION_RETRIES.with(|pending| {
        pending.borrow_mut().remove(&(hwnd.0 as isize)).unwrap_or_default()
    });
    let _ = unsafe { KillTimer(Some(hwnd), RENDER_RECOVERY_TIMER) };
    // Clear our snapshot before invoking any callback. New nested completions
    // arm another retry, while a stale WM_TIMER cannot consume a new job.
    for (index, msg) in COMPLETION_MESSAGES.into_iter().enumerate() {
        if mask & (1 << index) != 0 && unsafe { IsWindow(Some(hwnd)).as_bool() } {
            let _ = app.handle(hwnd, msg, WPARAM(0), LPARAM(0));
        }
    }
}
const VIEW_SETTLE_MS: u32 = 130;
const INK_SAVE_MS: u32 = 180;
const ZOOM_TIME: Duration = Duration::from_millis(170);
const SCENE_TRANSITION_TIME: Duration = Duration::from_millis(240);
const WELCOME_LOGO: &[u8] = include_bytes!("../assets/scoredraw.png");
const SPLASH_ART: &[u8] = include_bytes!("../assets/splash.png");

mod animation;
mod sessions;
mod drafts;
pub(crate) mod instance;
mod startup;
mod annotations;
mod direct2d;
mod shortcut;
mod turn_probe;
mod association;
mod browse;
mod tools;
use animation::{ANIMATION_FRAME, Animation};
mod chrome;
mod store_update;
mod trackpad;

pub fn show_startup_error(error: &Error) {
    let message = HSTRING::from(error.to_string());
    unsafe { MessageBoxW(None, &message, w!("ScoreDraw"), MB_OK | MB_ICONERROR) };
}

pub fn run(files: Vec<PathBuf>) -> Result<()> {
    let _drawing = canvas::Startup::new()?;
    // The UI thread is STA for the Windows file dialog. PDF calls run on a separate thread.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = run_window(files);
    unsafe { CoUninitialize() };
    result
}

fn run_window(files: Vec<PathBuf>) -> Result<()> {
    let store = Store::open().map_err(Error::from)?;
    let settings = store.settings().unwrap_or_default();
    crate::language::apply(settings.language);
    let state = RefCell::new(Reader {
        startup_pending: true,
        store: Some(store.clone()),

        tool: Tool::Pen,
        settings,
        frame_timing: std::env::var_os("SCOREDRAW_RENDER_TRACE").map(|_| animation::FrameTiming::default()),
        turn_probe: turn_probe::Probe::from_env(),
        ..Reader::default()
    });
    // The stack-owned state outlives the window and is removed from its data slot on destruction.
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let icon = LoadImageW(
            Some(instance),
            PCWSTR(std::ptr::without_provenance(101)),
            IMAGE_ICON,
            128,
            128,
            LR_SHARED,
        )
        .map_or(HICON::default(), |handle| HICON(handle.0));
        let instance_class = instance::class_name();
        let class_name = PCWSTR(instance_class.as_ptr());
        let class = WNDCLASSW {
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icon,
            hInstance: instance,
            lpszClassName: class_name,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(Error::from_thread());
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("ScoreDraw"),
            chrome::READER_WINDOW_STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            940,
            880,
            None,
            None,
            Some(instance),
            Some((&raw const state).cast::<c_void>()),
        )?;
        crate::dialog::dark_title(hwnd);
        let launched_with_pdf = !files.is_empty();
        let mut splash = Some(startup::Splash::show(instance, hwnd)?);
        if let Ok(mut app) = state.try_borrow_mut() {
            app.welcome_logo = canvas::Bitmap::from_png(WELCOME_LOGO);
            app.recent = store.recent().unwrap_or_default();
            app.workspace.previous = store.resume_workspace().unwrap_or_default();
            app.favorites = store.favorites().unwrap_or_default();
            app.animation = Animation::new(hwnd).ok();
            app.trackpad = trackpad::Trackpad::register(hwnd);
            let (requests, responses) = match render_queue::spawn(hwnd, store.thumbnail_cache()) {
                Ok(channels) => channels,
                Err(error) => {
                    let _ = DestroyWindow(hwnd);
                    return Err(Error::from(error));
                }
            };
            app.requests = Some(requests);
            app.responses = Some(responses);
            match Saver::start(Some(hwnd)) {
                Ok(saver) => app.saver = Some(saver),
                Err(error) => {
                    let _ = DestroyWindow(hwnd);
                    return Err(Error::from(error));
                }
            }
        }
        let interrupted = store.recovery_workspace().unwrap_or_default()
            .filter(|session| drafts::has_interrupted_drafts(&store, session));
        if let Some(session) = &interrupted {
            let _ = store.save_workspace(Some(session));
            state.borrow_mut().workspace.previous = Some(session.clone());
        }
        let restore = if interrupted.is_none() && (launched_with_pdf || settings.startup_behavior == StartupBehavior::Restore) {
            state.borrow().workspace.previous.clone().filter(|session| !session.tabs.is_empty())
        } else { None };
        let mut interrupted = interrupted;
        let restores_session = restore.is_some();
        if let Some(session) = restore {
            state.borrow_mut().restore_workspace(hwnd, sessions::with_opened_pdfs(session, &files));
        } else if launched_with_pdf {
            state.borrow_mut().open(hwnd, files.clone(), false);
        }
        if let Some(splash) = &splash { splash.arm_deadline(hwnd); }
        let mut _store_check = None;
        let mut message = MSG::default();
        loop {
            if let Some(waiting) = &splash {
                let ready = {
                    let app = state.borrow();
                    app.visible.is_some() || app.workspace.tabs.is_empty()
                        || app.startup_notice.borrow().is_some()
                };
                if waiting.can_show_main(ready) {
                    let _ = KillTimer(Some(hwnd), startup::TIMER);
                    let notice = {
                        let mut app = state.borrow_mut();
                        app.startup_pending = false;
                        app.scene_transition = None;
                        app.startup_notice.get_mut().take()
                    };
                    drop(splash.take());
                    direct2d::trace(format_args!("Startup main window released"));
                    let _ = ShowWindow(hwnd, SW_SHOWMAXIMIZED);
                    // The launcher may override the first ShowWindow call.
                    if !IsZoomed(hwnd).as_bool() { let _ = ShowWindow(hwnd, SW_MAXIMIZE); }
                    repaint(hwnd);
                    let _ = UpdateWindow(hwnd);
                    post(hwnd, CHECK_STORE_UPDATE);
                    if !launched_with_pdf && !restores_session && interrupted.is_none() { post(hwnd, DEFAULT_PDF); }
                    if let Some(saved) = interrupted.take()
                        && crate::dialog::recover_annotations_choice(hwnd).unwrap_or(false)
                    {
                        state.borrow_mut().restore_workspace(hwnd, sessions::with_opened_pdfs(saved, &files));
                    }
                    if let Some(notice) = notice {
                        let title = HSTRING::from(notice);
                        MessageBoxW(Some(hwnd), &title, w!("ScoreDraw"), MB_OK | MB_ICONWARNING);
                    }
                }
            }
            if IsWindow(Some(hwnd)).as_bool() && deferred_completion_pending(hwnd) {
                recover_completions(hwnd, &mut state.borrow_mut());
            }
            if !state.borrow().startup_pending && IsWindow(Some(hwnd)).as_bool() {
                let mut app = state.borrow_mut();
                if app.annotation_job.is_none() && app.exporting.is_none() && app.close_batch.is_none() {
                    let files = instance::take_pending();
                    if !files.is_empty() { app.open(hwnd, files, false); }
                }
            }
            // Recent PDF checks run off-thread; consume the result only here,
            // where the app-styled modal may safely pump window messages.
            if IsWindow(Some(hwnd)).as_bool() { browse::poll_recent_open(hwnd, &state); }
            match GetMessageW(&mut message, None, 0, 0).0 {
                -1 => {
                    let _ = DestroyWindow(hwnd);
                    return Err(Error::from_thread());
                }
                0 => {
                    let open_store = state.borrow().open_store_on_exit;
                    drop(state);
                    if open_store { store_update::open_listing(HWND::default()); }
                    return Ok(());
                }
                _ if message.hwnd == hwnd && message.message == WM_TIMER
                    && message.wParam.0 == startup::TIMER => {
                    let _ = KillTimer(Some(hwnd), startup::TIMER);
                    if let Some(waiting) = &splash { waiting.arm_deadline(hwnd); }
                }
                _ if message.hwnd == hwnd && matches!(message.message, instance::OPEN_FORWARDED | browse::RECENT_PROBE) => {}
                _ if message.hwnd == hwnd && message.message == drafts::CLOSE => {
                    let target = drafts::CloseTarget::from_message(message.wParam);
                    let window = target.is_window();
                    let files = state.borrow_mut().close_plan(hwnd, target);
                    if let Some(files) = files {
                        use crate::dialog::UnsavedAnnotationsChoice as Choice;
                        let detached = state.borrow().detached_for_close(target);
                        let clean = files.is_empty() && detached.is_empty();
                        let choice = if clean { Ok(Choice::Discard) } else {
                            let mut affected: Vec<_> = files.iter().map(|file| file.path.clone()).collect();
                            for item in &detached {
                                if !affected.iter().any(|path| sessions::path_key(path) == sessions::path_key(&item.path)) {
                                    affected.push(item.path.clone());
                                }
                            }
                            if detached.is_empty() { crate::dialog::unsaved_annotations_choice(hwnd, &affected, window) }
                            else { crate::dialog::closing_recovery_choice(hwnd, &affected, window) }
                        };
                        let save = match choice {
                            Ok(Choice::Save) => true,
                            Ok(Choice::Discard) => false,
                            Ok(Choice::Cancel) => continue,
                            Err(error) => { state.borrow_mut().show_error(hwnd, &error.to_string()); continue; }
                        };
                        // Collect both decisions before committing or retiring any PDF drafts.
                        // A cancellation in the second dialog leaves the PDFs and session intact.
                        let (has_tabs, behavior) = {
                            let app = state.borrow();
                            (!app.workspace.tabs.is_empty(), app.settings.close_session_behavior)
                        };
                        use crate::data::CloseSessionBehavior as Behavior;
                        let session = match (window && has_tabs, behavior) {
                            (true, Behavior::Ask) => match crate::dialog::close_session_choice(hwnd) {
                                Ok(Some((keep, remember))) => drafts::SessionOnClose { keep, remember },
                                Ok(None) => continue,
                                Err(error) => { state.borrow_mut().show_error(hwnd, &error.to_string()); continue; }
                            },
                            (true, Behavior::Forget) => drafts::SessionOnClose { keep: false, remember: false },
                            _ => drafts::SessionOnClose { keep: true, remember: false },
                        };
                        if clean {
                            let mut app = state.borrow_mut();
                            if let drafts::CloseTarget::Tab(index) = target { app.close_clean_tab(hwnd, index); }
                            else { app.finish_close_with_recovery(hwnd, target, &[], session); }
                        } else if save {
                            match drafts::choose_recovery_copies(hwnd, &detached) {
                                Ok(Some(copies)) => state.borrow_mut().begin_close_batch(hwnd, target, files, true, copies, session),
                                Ok(None) => {}
                                Err(error) => state.borrow_mut().show_error(hwnd, &error),
                            }
                        } else {
                            state.borrow_mut().begin_close_batch(hwnd, target, files, false, Vec::new(), session);
                        }
                    }
                }
                _ if message.hwnd == hwnd && message.message == PICK_PDF => {
                    // The dialog pumps messages. Leave reader state unborrowed while it runs.
                    match choose_files(hwnd, true) {
                        Ok(files) => state.borrow_mut().open(hwnd, files, false),
                        Err(error) => {
                            let text = HSTRING::from(error.to_string());
                            MessageBoxW(Some(hwnd), &text, w!("ScoreDraw"), MB_OK | MB_ICONWARNING);
                        }
                    }
                }
                _ if message.hwnd == hwnd && message.message == OPEN_LIBRARY => {
                    let result = store.setlist_catalog().map_err(|error| error.to_string()).and_then(|catalog| {
                        if !catalog.unavailable.is_empty() {
                            let details = catalog.unavailable.join("\r\n");
                            let message = trf!(
                                "Alcune scalette non possono essere lette. I file non sono stati modificati; le altre scalette restano disponibili.\r\n\r\n{details}",
                                "Some setlists could not be read. Their files have not been changed; the other setlists remain available.\r\n\r\n{details}"
                            );
                            let _ = crate::dialog::notice(hwnd, tr!("Scalette non disponibili", "Unavailable setlists"), &message);
                        }
                        let lists = catalog.lists;
                        let (open, active) = {
                            let mut app = state.borrow_mut();
                            app.bind_setlist_ids(&lists);
                            let open = app.workspace.tabs.iter().filter_map(|tab| tab.setlist_id.clone()).collect::<Vec<_>>();
                            let active = app.workspace.tabs.get(app.workspace.active).and_then(|tab| tab.setlist_id.clone());
                            (open, active)
                        };
                        crate::library::show(hwnd, &store, lists, open, active)
                    });
                    match result {
                        Ok(Some(list)) => state.borrow_mut().open_setlist(hwnd, list),
                        Ok(None) => {}
                        Err(error) => {
                            crate::dialog::message(
                                hwnd,
                                tr!("Scalette · ScoreDraw", "Setlists · ScoreDraw"),
                                &error,
                                MB_OK | MB_ICONWARNING,
                            );
                        }
                    }
                }
                _ if message.hwnd == hwnd && message.message == OPEN_SETTINGS => tools::settings_dialog(hwnd, &state),

                _ if message.hwnd == hwnd && message.message == browse::ADD => browse::add_dialog(hwnd,&state),
                _ if message.hwnd == hwnd && message.message == browse::IMPORT => browse::import_dialog(hwnd,&state),
                _ if message.hwnd == hwnd && message.message == browse::APPLY => browse::apply_dialog(hwnd,&state),
                _ if message.hwnd == hwnd && message.message == browse::EXIT => browse::exit_dialog(hwnd,&state,message.wParam.0 != 0),
                _ if message.hwnd == hwnd && message.message == annotations::SAVE => {
                    annotations::save_dialog(hwnd, &state, message.wParam.0 != 0);
                }
                _ if message.hwnd == hwnd && message.message == annotations::MENU => annotations::menu_dialog(hwnd, &state),
                _ if message.hwnd == hwnd && message.message == annotations::DELETE => annotations::delete_dialog(hwnd, &state),
                _ if message.hwnd == hwnd && message.message == annotations::FLATTEN => tools::export_annotations_dialog(hwnd, &state, &store),
                _ if message.hwnd == hwnd && message.message == OPEN_PREFERENCES => {
                    let initial = {
                        let app = state.borrow();
                        app.tool.style(&app.settings).color
                    };
                    if let Some(color) = crate::preferences::pick(hwnd, initial) {
                        state.borrow_mut().event(hwnd, Event::Color(color));
                    }
                }
                _ if message.hwnd == hwnd && message.message == EDIT_TUNING => {
                    let initial = state.borrow().settings.tuning_hz.to_string();
                    if let Ok(Some(value)) = crate::dialog::prompt_text(
                        hwnd, tr!("Accordatura di riferimento", "Reference tuning"),
                        tr!("Frequenza del La in Hz (400–480)", "A frequency in Hz (400–480)"),
                        &initial, tr!("Applica", "Apply"),
                        |text| text.parse::<u16>().ok().filter(|hz| (400..=480).contains(hz))
                            .map(|_| ()).ok_or(tr!("Inserisci un valore da 400 a 480.", "Enter a value from 400 to 480.")),
                    ) && let Ok(tuning_hz) = value.parse() {
                        let mut app = state.borrow_mut();
                        let settings = Settings { tuning_hz, ..app.settings };
                        if app.commit_settings(hwnd, settings) {
                            app.sound.tick(tuning_hz);
                            repaint(hwnd);
                        }
                    }
                }
                _ if message.hwnd == hwnd && message.message == EXPORT_PDF => {
                    tools::export_dialog(hwnd, &state, &store);
                }
                _ if message.hwnd == hwnd && message.message == EDIT_BOOKMARK => {
                    tools::bookmark_dialog(hwnd, &state);
                }
                _ if message.hwnd == hwnd && message.message == SHOW_ABOUT => {
                    tools::show_about(hwnd);
                }
                _ if message.hwnd == hwnd && message.message == SHOW_FEEDBACK => {
                    tools::show_feedback(hwnd);
                }
                _ if message.hwnd == hwnd && message.message == SHOW_EXPORT_REPORT => {
                    let report = state.borrow_mut().export_report.take();
                    if let Some(report) = report {
                        let _ = crate::dialog::reading(
                            hwnd,
                            tr!("Esito dell’incorporazione", "PDF update results"),
                            &report,
                        );
                    }
                }
                _ if message.hwnd == hwnd && message.message == DEFAULT_PDF => {
                    association::prompt(hwnd, &state, message.wParam.0 != 0);
                }
                _ if message.hwnd == hwnd && message.message == CHECK_STORE_UPDATE => {
                    _store_check = store_update::Check::start(hwnd).ok();
                }
                _ => {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COPYDATA { return instance::receive(hwnd, lp); }
        if msg == WM_NCCREATE {
            let create = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        if msg == WM_NCDESTROY {
            COMPLETION_RETRIES.with(|pending| { pending.borrow_mut().remove(&(hwnd.0 as isize)); });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        if msg == WM_DESTROY {
            SetThreadExecutionState(ES_CONTINUOUS);
            PostQuitMessage(0);
            return LRESULT(0);
        }
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Reader>;
        if let Some(result) = chrome::frame_message(hwnd, msg, wp, lp) {
            if msg == WM_NCHITTEST && result.0 == HTCAPTION as isize
                && let Some(state) = state.as_ref() && let Ok(reader) = state.try_borrow()
            {
                let mut point = point_from_mouse(lp);
                let _ = ScreenToClient(hwnd, &mut point);
                if reader.document_hit(&Layout::new(hwnd, reader.fullscreen.is_some()), point).is_some() {
                    return LRESULT(HTCLIENT as isize);
                }
            }
            return result;
        }
        // Some Win32 APIs dispatch messages synchronously. Avoid a second mutable borrow.
        if let Some(state) = state.as_ref() {
            if let Ok(mut app) = state.try_borrow_mut() {
                if msg == WM_TIMER && wp.0 == RENDER_RECOVERY_TIMER {
                    recover_completions(hwnd, &mut app);
                    return LRESULT(0);
                }
                forget_completion(hwnd, msg);
                if let Some(result) = app.handle(hwnd, msg, wp, lp) { return result; }
            } else if defer_completion(hwnd, msg) {
                // Do not discard worker completion merely because a native
                // callback dispatches it inside an already-borrowed Reader.
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}


#[cfg(test)]
mod response_recovery_tests {
    use super::*;

    // Exercise native dispatch with the Reader deliberately already borrowed.
    fn with_recovery_window(reader: Reader, f: impl FnOnce(HWND, &RefCell<Reader>)) {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw completion recovery test"),
            WS_POPUP, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let reader = RefCell::new(reader);
        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) {
                COMPLETION_RETRIES.with(|pending| { pending.borrow_mut().remove(&(self.0.0 as isize)); });
                unsafe {
                    let _ = KillTimer(Some(self.0), RENDER_RECOVERY_TIMER);
                    SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _window = HiddenWindow(hwnd);
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const reader) as isize); }
        f(hwnd, &reader);
    }

    fn send_lost_completion(hwnd: HWND, state: &RefCell<Reader>, msg: u32) {
        let _borrow = state.borrow_mut();
        unsafe { window_proc(hwnd, msg, WPARAM(0), LPARAM(0)); }
    }

    fn drain_recovery_timer(hwnd: HWND) {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut message = MSG::default();
        loop {
            if unsafe { PeekMessageW(&mut message, Some(hwnd), WM_TIMER, WM_TIMER, PM_REMOVE) }.as_bool()
                && message.wParam.0 == RENDER_RECOVERY_TIMER
            {
                unsafe { window_proc(hwnd, message.message, message.wParam, message.lParam); }
                return;
            }
            assert!(Instant::now() < deadline, "completion watchdog was not delivered");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn lost_export_and_annotation_completions_coalesce_without_double_delivery() {
        let (export, exporting) = mpsc::channel();
        let (annotation, annotation_job) = mpsc::channel();
        export.send(Err("synthetic export result".to_owned())).unwrap();
        annotation.send(Err("synthetic annotation result".to_owned())).unwrap();
        with_recovery_window(Reader {
            exporting: Some(exporting), annotation_job: Some(annotation_job), original_export: true,
            ..Reader::default()
        }, |hwnd, state| {
            send_lost_completion(hwnd, state, PDF_EDIT_RESULT);
            send_lost_completion(hwnd, state, annotations::RESULT);
            send_lost_completion(hwnd, state, annotations::RESULT); // coalesced
            assert!(state.borrow().exporting.is_some() && state.borrow().annotation_job.is_some());
            // A normally dispatched completion retires only its own pending bit.
            unsafe { window_proc(hwnd, PDF_EDIT_RESULT, WPARAM(0), LPARAM(0)); }
            assert!(state.borrow().exporting.is_none());
            assert!(state.borrow().annotation_job.is_some() && deferred_completion_pending(hwnd));
            drain_recovery_timer(hwnd);
            assert!(state.borrow().annotation_job.is_none());
            assert!(state.borrow().export_report.as_deref().unwrap().contains("synthetic annotation result"));
            assert!(!state.borrow().original_export && !deferred_completion_pending(hwnd));
        });
    }

    #[test]
    fn lost_save_completion_releases_waiting_close() {
        with_recovery_window(Reader { close_after_save: Some(drafts::CloseTarget::Tab(99)), ..Reader::default() },
            |hwnd, state| {
                send_lost_completion(hwnd, state, SAVE_RESULT);
                assert!(state.borrow().close_after_save.is_some());
                drain_recovery_timer(hwnd);
                assert!(state.borrow().close_after_save.is_none());
                let mut close = MSG::default();
                assert!(unsafe { PeekMessageW(&mut close, Some(hwnd), drafts::CLOSE, drafts::CLOSE, PM_REMOVE) }.as_bool());
                assert_eq!(close.wParam.0, 101);
                assert!(!deferred_completion_pending(hwnd));
            });
    }

    #[test]
    fn lost_batch_completion_releases_job_and_stale_timer_cannot_consume_next_batch() {
        let (done, result) = mpsc::channel();
        done.send(drafts::BatchOutcome::default()).unwrap();
        let batch = |result| drafts::Batch {
            target: drafts::CloseTarget::Tab(99),
            session: drafts::SessionOnClose { keep: false, remember: false },
            detached: Vec::new(), result,
        };
        with_recovery_window(Reader { close_batch: Some(batch(result)), original_export: true, ..Reader::default() },
            |hwnd, state| {
                send_lost_completion(hwnd, state, drafts::BATCH_DONE);
                assert!(state.borrow().close_batch.is_some());
                drain_recovery_timer(hwnd);
                assert!(state.borrow().close_batch.is_none() && !state.borrow().original_export);
                let (_not_yet_done, result) = mpsc::channel();
                state.borrow_mut().close_batch = Some(batch(result));
                unsafe { window_proc(hwnd, WM_TIMER, WPARAM(RENDER_RECOVERY_TIMER), LPARAM(0)); }
                assert!(state.borrow().close_batch.is_some());
                // Even a duplicate native notification must not synchronously wait.
                unsafe { window_proc(hwnd, drafts::BATCH_DONE, WPARAM(0), LPARAM(0)); }
                assert!(state.borrow().close_batch.is_some());
            });
    }
    #[test]
    fn lost_render_notification_recovers_while_idle_without_a_second_response() {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw response recovery test"),
            WS_POPUP, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let key = PageKey { session: 8, index: 1, width: 4, height: 5 };
        let frame = Arc::new(Frame { width: 4, height: 5, pixels: vec![248; 80] });
        let (sender, receiver) = mpsc::channel();
        let reader = RefCell::new(Reader {
            session: 8, queued: vec![key], responses: Some(receiver), ..Reader::default()
        });
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const reader) as isize); }
        sender.send(Response::Rendered(key, frame.clone())).unwrap();

        // Simulate Win32's nested dispatch while the Reader is mutably borrowed.
        // This is the last result: no subsequent worker notification or input.
        {
            let _borrow = reader.borrow_mut();
            unsafe { window_proc(hwnd, render_queue::RENDER_RESULT, WPARAM(0), LPARAM(0)); }
        }
        assert!(reader.borrow().cache.is_empty());
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut message = MSG::default();
        let mut nested_retry = false;
        while !reader.borrow().cache.contains_key(&key) && Instant::now() < deadline {
            if unsafe { PeekMessageW(&mut message, Some(hwnd), WM_TIMER, WM_TIMER, PM_REMOVE) }.as_bool() {
                if message.wParam.0 == RENDER_RECOVERY_TIMER && !nested_retry {
                    // A retry can itself be delivered during reentrancy. Leave
                    // the repeating timer armed until the borrow is available.
                    let _borrow = reader.borrow_mut();
                    unsafe { window_proc(hwnd, message.message, message.wParam, message.lParam); }
                    nested_retry = true;
                } else {
                    unsafe { window_proc(hwnd, message.message, message.wParam, message.lParam); }
                }
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let recovered = {
            let app = reader.borrow();
            app.queued.is_empty() && app.cache.get(&key).is_some_and(|cached| Arc::ptr_eq(cached, &frame))
        };
        unsafe {
            let _ = KillTimer(Some(hwnd), RENDER_RECOVERY_TIMER);
            let _ = KillTimer(Some(hwnd), PAGE_PREPARE_TIMER);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        assert!(nested_retry && recovered, "The queued result must be drained without pointer input or a later result");
    }
}

#[derive(Default)]
struct Reader {
    startup_pending: bool,
    startup_notice: RefCell<Option<String>>,
    workspace: sessions::Workspace,
    dirty_documents: HashMap<String, ScoreFile>,
    retained_pdfs: HashMap<String, data::RetainedPdf>,
    live_checkpoint: Option<crate::data::ResumeWorkspace>,
    editing_saved_session: bool,
    showing_workspace_home: bool,
    close_batch: Option<drafts::Batch>,
    annotation_job: Option<mpsc::Receiver<std::result::Result<annotations::Saved, String>>>,
    annotations_hidden: bool,
    annotation_marks: HashMap<u32, Arc<Vec<crate::ink::Mark>>>,
    appearance_changes: HashMap<u32, (u64, Vec<crate::pdf_edit::AppearanceEdit>)>,
    appearance_revision: u64,
    scene_transition: Option<SceneTransition>,
    welcome_logo: Option<canvas::Bitmap>,
    recent: Vec<ReadingPosition>,
    reading_dirty: bool,
    browser: browse::Browser,
    session: u64,
    requests: Option<mpsc::Sender<Request>>,
    responses: Option<mpsc::Receiver<Response>>,
    scores: Vec<ScoreInfo>,
    total: u32,
    selected: u32,
    concert: bool,
    store_update_available: bool,
    desired: Option<PageKey>,
    visible: Option<(PageKey, Arc<Frame>)>,
    cache: HashMap<PageKey, Arc<Frame>>,
    queued: Vec<PageKey>,
    status: String,
    fullscreen: Option<WINDOWPLACEMENT>,
    touch: Touch,
    wheel: PageWheel,
    trackpad: Option<trackpad::Trackpad>,
    view: View,
    view_moving: bool,
    view_panning: bool,
    zoom_animation: Option<ZoomAnimation>,
    mouse_pan: Option<POINT>,
    settings: Settings,
    store: Option<Store>,
    ink: Ink,
    tool: Tool,
    radial: Radial,
    overlay: Overlay,
    sound: Sound,
    tempo_taps: std::collections::VecDeque<Instant>,
    favorites: Favorites,
    collapsed_bookmarks: std::collections::HashSet<usize>,
    bookmark_edit: Option<Event>,
    bookmark_add_menu: bool,
    bookmark_scroll_y: Option<i32>,
    bookmark_wheel_delta: i32,
    resume_page: Option<u32>,
    original_export: bool,
    utilities_activity: Option<Instant>,
    bookmarks: Option<Bookmarks>,
    bookmark_source: Option<ScoreFile>,
    bookmark_status: String,
    bookmark_loading: Option<mpsc::Receiver<std::result::Result<Bookmarks, String>>>,
    bookmark_loading_since: Option<Instant>,
    pending_drawer: Option<Sheet>,
    drawer_tool: Option<Tool>,
    exporting: Option<mpsc::Receiver<std::result::Result<tools::Finalized, String>>>,
    export_report: Option<String>,
    toast: Option<tools::Toast>,
    close_after_export: Option<drafts::CloseTarget>,
    animation: Option<Animation>,
    frame_timing: Option<animation::FrameTiming>,
    turn_probe: Option<turn_probe::Probe>,
    slider_original: Option<Settings>,
    chrome_menu: Option<chrome::Menu>,
    chrome_visual: Option<chrome::Menu>,
    overlay_hover: Option<POINT>,
    mouse_tracking: bool,
    chrome_hover: Option<chrome::Target>,
    chrome_press: Option<(u32, chrome::Target)>,
    saver: Option<Saver>,
    ink_save_pending: bool,
    close_after_save: Option<drafts::CloseTarget>,
    open_store_on_exit: bool,
    close_document_after_save: Option<usize>,
    recovered_page: bool,
    paint_buffer: Option<Surface>,
    direct2d: Option<direct2d::Renderer>,
    direct2d_unavailable: bool,
    blend_buffer: RefCell<Option<Surface>>,
    page_surface: Option<PageSurface>,
    parked_motion_surface: Option<PageSurface>,
    prepared_neighbors: HashMap<PageKey, PreparedPage>,
    animate_next_turn: bool,
    page_animation: Option<PageAnimation>,
    page_direction: i32,
    last_turn_request: Option<Instant>,
    rapid_turn: bool,
    ink_preview_damage: Option<RECT>,
    page_drag: Option<PageDrag>,
}

impl Reader {
    fn handle(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if matches!(msg, WM_POINTERDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN
            | WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_KEYDOWN | WM_SIZE)
            && self.scene_transition.take().is_some()
        {
            repaint(hwnd);
        }
        if matches!(
            msg,
            WM_MOUSEMOVE | WM_NCMOUSEMOVE | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
        ) && !self.ink.is_drawing()
        {
            self.reveal_utilities(hwnd);
        }
        if msg == WM_MOUSEMOVE && self.fullscreen.is_none() {
            self.update_chrome_hover(hwnd, point_from_mouse(lp));
        } else if matches!(msg, WM_MOUSELEAVE | WM_NCMOUSEMOVE)
            && self.chrome_hover.take().is_some()
            && let Some(strip) = Layout::new(hwnd, false).strip
        {
            repaint_rect(hwnd, strip.rect);
        }
        if msg == WM_MOUSEMOVE {
            if !self.mouse_tracking {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                self.mouse_tracking = unsafe { TrackMouseEvent(&mut tracking) }.is_ok();
            }
            let point = Some(point_from_mouse(lp));
            self.browse_hover(hwnd, point);
            self.hover_document_tabs(hwnd, point);
            self.hover_radial(hwnd, point);
            self.hover_overlays(hwnd, point);
        } else if matches!(msg, WM_MOUSELEAVE | WM_NCMOUSEMOVE) {
            if msg == WM_MOUSELEAVE { self.mouse_tracking = false; }
            self.browse_hover(hwnd, None);
            self.hover_document_tabs(hwnd, None);
            self.hover_radial(hwnd, None);
            self.hover_overlays(hwnd, None);
        }
        match msg {
            WM_COMMAND if self.search_command(hwnd, wp) => {}
            browse::SEARCH_KEY => self.search_key(hwnd, wp.0),
            WM_CTLCOLOREDIT if unsafe { GetDlgCtrlID(HWND(lp.0 as _)) } == i32::from(browse::SEARCH_ID) => unsafe {
                let dc = HDC(wp.0 as _);
                SetTextColor(dc, TEXT);
                SetBkColor(dc, SURFACE);
                SetDCBrushColor(dc, SURFACE);
                return Some(LRESULT(GetStockObject(DC_BRUSH).0 as isize));
            },
            COPY_NOTICE => {
                let message = match (wp.0, lp.0 != 0) {
                    (1, true) => tr!("Versione copiata", "Version copied"),
                    (2, true) => tr!("Indirizzo copiato", "Address copied"),
                    (_, false) => tr!("Copia non riuscita. Riprova.", "Couldn't copy. Try again."),
                    _ => return None,
                };
                self.notify(hwnd, message.to_owned());
            }
            WM_PAINT => self.paint(hwnd),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => unsafe {
                self.prepared_neighbors.clear();
                self.schedule_neighbor(hwnd);
                self.page_animation = None;
                self.zoom_animation = None;
                SetTimer(Some(hwnd), RESIZE_TIMER, VIEW_SETTLE_MS, None);
                if self.visible.is_some() {
                    self.animate(hwnd);
                }
                repaint(hwnd);
            },
            WM_TIMER if wp.0 == RESIZE_TIMER => {
                let _ = unsafe { KillTimer(Some(hwnd), RESIZE_TIMER) };
                if self.page_grid_open() {
                    self.update_thumbnails(hwnd, &Layout::new(hwnd, self.fullscreen.is_some()));
                }
                if self.zoom_animation.is_none() {
                    if self.ink.is_drawing() {
                        self.defer_view_refresh(hwnd);
                    } else {
                        self.view_moving = false;
                        self.view_panning = false;
                        self.refresh(hwnd);
                    }
                }
            }
            WM_TIMER if wp.0 == INK_SAVE_TIMER => {
                self.save_ink(hwnd);
            }
            WM_TIMER if wp.0 == READING_SAVE_TIMER => self.save_reading_position(hwnd),
            WM_TIMER if wp.0 == THUMBNAIL_WARMUP_TIMER => self.warm_thumbnails(hwnd),
            WM_TIMER if wp.0 == GRID_LOADING_TIMER => self.tick_grid_loading(hwnd),
            WM_TIMER if wp.0 == BOOKMARK_LOADING_TIMER => self.tick_bookmark_loading(hwnd),
            WM_TIMER if wp.0 == PAGE_PREPARE_TIMER => self.prepare_neighbor(hwnd),
            WM_TIMER | ANIMATION_FRAME if msg == ANIMATION_FRAME || wp.0 == RADIAL_TIMER => {
                // A normal posted frame drives the animation at its original
                // cadence. If a modal/reentrant loop consumed one while Reader
                // was borrowed, this recurring, low-priority timer recovers it.
                if msg == WM_TIMER && self.animation.as_ref().is_some_and(|clock| !clock.watchdog_due()) {
                    return Some(LRESULT(0));
                }
                let finished = self.animate_frame(hwnd);
                // WM_PAINT is normally generated only after the input queue drains.
                // Render the invalidated region now, even during continuous pointer input.
                if unsafe { GetUpdateRect(hwnd, None, false) }.as_bool() {
                    self.paint(hwnd);
                    if let Some(timing) = &mut self.frame_timing {
                        timing.painted(Instant::now());
                    }
                }
                if let Some(clock) = &self.animation {
                    clock.presented();
                }
                if finished && let Some(timing) = &mut self.frame_timing {
                    timing.finish();
                }
            }
            WM_TIMER if wp.0 == AUDIO_TIMER => {
                let playing = self.sound.running(0);
                if self.sound.tick(self.settings.tuning_hz) {
                    let layout = Layout::new(hwnd, self.fullscreen.is_some());
                    self.repaint_audio(hwnd, &layout);
                    if playing != self.sound.running(0) {
                        let (bounds, scale) = self.radial_area(&layout);
                        repaint_rect(hwnd, self.radial.footprint(bounds, scale));
                    }
                }
                if !self.sound.running(0) && !self.sound.running(1) {
                    let _ = unsafe { KillTimer(Some(hwnd), AUDIO_TIMER) };
                }
            }
            WM_TIMER if wp.0 == sessions::TAB_TIMER => self.document_tab_timer(hwnd),
            WM_TIMER if wp.0 == TOAST_TIMER => self.tick_toast(hwnd),
            WM_TIMER if wp.0 == UTILITIES_TIMER => self.check_utilities_idle(hwnd),
            WM_DPICHANGED => unsafe {
                let rect = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            },
            WM_GETMINMAXINFO => unsafe {
                let minimum = &mut *(lp.0 as *mut MINMAXINFO);
                minimum.ptMinTrackSize = POINT { x: 410, y: 430 };
            },
            render_queue::RENDER_RESULT => self.receive(hwnd),
            STORE_UPDATE_AVAILABLE => {
                self.store_update_available = true;
                if !self.performing() {
                    repaint(hwnd);
                }
            }
            PDF_EDIT_RESULT => self.pdf_edit_result(hwnd),
            annotations::RESULT => self.receive_annotations(hwnd),
            browse::RESULT => self.receive_organizer(hwnd),
            drafts::BATCH_DONE => self.finish_close_batch(hwnd),
            SAVE_RESULT => {
                if !matches!(self.save_status(), SaveStatus::Saving)
                    && let Some(target) = self.close_after_save.take()
                {
                    self.close_document_after_save = None;
                    target.post(hwnd);
                } else if !matches!(self.save_status(), SaveStatus::Saving)
                    && let Some(index) = self.close_document_after_save.take()
                {
                    self.close_tab(hwnd, index);
                }
                let layout = Layout::new(hwnd, self.fullscreen.is_some());
                repaint_rect(hwnd, layout.save_notice());
                let (bounds, scale) = self.radial_area(&layout);
                repaint_rect(hwnd, self.radial.hub(bounds, scale));
            }
            WM_CLOSE if self.organizer_open() => self.request_organizer_exit(hwnd, true),
            WM_CLOSE => {
                let _ = unsafe { PostMessageW(Some(hwnd), drafts::CLOSE, WPARAM(1), LPARAM(0)) };
            }
            WM_KEYDOWN if self.organizer_open() => self.organizer_key(hwnd,wp.0),
            WM_KEYDOWN if wp.0 == 0x46 && unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0
                && self.focus_browse_search(hwnd) => {}
            WM_KEYDOWN if wp.0 == 0x09 && unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                let backwards = unsafe { GetKeyState(0x10) } < 0;
                self.cycle_documents(hwnd, backwards);
            }
            WM_KEYDOWN if wp.0 == 0x53 && unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                let save_as = unsafe { GetKeyState(0x10) } < 0;
                let _ = unsafe { PostMessageW(Some(hwnd), annotations::SAVE, WPARAM(save_as as usize), LPARAM(0)) };
            }
            WM_KEYDOWN if self.page_grid_open() && wp.0 != 0x1b => self.grid_key_down(hwnd, wp.0),
            WM_KEYDOWN => match wp.0 {
                0x25 | 0x21 => self.turn(hwnd, -1),
                0x27 | 0x22 | 0x20 => self.turn(hwnd, 1),
                0x7a => self.toggle_fullscreen(hwnd),
                0x2e if self.can_delete_shape() => self.delete_shape(hwnd),
                0x1b if self.cancel_document_drag(hwnd) => {},
                0x1b if self.chrome_menu == Some(chrome::Menu::Annotations) => {
                    self.chrome_menu = Some(chrome::Menu::Edit);
                    repaint(hwnd);
                }
                0x1b if self.chrome_menu.take().is_some() => repaint(hwnd),
                0x1b if self.overlay.drawer => self.close_drawer(hwnd),
                0x1b if self.radial.open => {
                    self.radial.open = false;
                    self.animate(hwnd);
                }
                0x1b if self.fullscreen.is_some() => self.toggle_fullscreen(hwnd),
                0x30 if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                    self.reset_view(hwnd);
                }
                0xbb | 0x6b | 0xbd | 0x6d if !self.ink.is_drawing() => {
                    self.zoom_step(hwnd, if matches!(wp.0, 0xbb | 0x6b) { 1 } else { -1 });
                }
                0x4f if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                    request_file_picker(hwnd)
                }
                0x57 if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => self.close_document(hwnd),
                0x4c if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => post(hwnd, OPEN_LIBRARY),
                0x47 if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                    self.open_sheet(hwnd, Sheet::Page)
                }
                0x42 if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                    self.open_sheet(hwnd, Sheet::Bookmarks)
                }
                0x4d if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                    self.command(hwnd, Command::Metronome)
                }
                0x54 if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => {
                    self.command(hwnd, Command::Tuner)
                }
                0x5a if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => self.undo_ink(hwnd),
                0x59 if unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0 => self.redo_ink(hwnd),
                _ => return None,
            },
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if {
                let mut point = point_from_mouse(lp);
                let _ = unsafe { ScreenToClient(hwnd, &mut point) };
                let delta = (wp.0 >> 16) as i16 as i32;
                self.document_tab_wheel(hwnd, point, delta, msg == WM_MOUSEHWHEEL)
                    || msg == WM_MOUSEWHEEL && self.browse_wheel(hwnd, point, delta)
            } => {}
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if self.organizer_open() => {},
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if !self.ink.is_drawing() && self.total > 0 => {
                let mut point = point_from_mouse(lp);
                let _ = unsafe { ScreenToClient(hwnd, &mut point) };
                let delta = (wp.0 >> 16) as i16 as i32;
                let horizontal = msg == WM_MOUSEHWHEEL;
                if !horizontal && wp.0 & 8 != 0 {
                    let at = (point.x as f32, point.y as f32);
                    self.transform_view(hwnd, at, at, 1.25_f32.powf(delta as f32 / 120.0));
                } else if !horizontal
                    && (self.favorite_wheel(hwnd, point, delta) || self.bookmark_wheel(hwnd, point, delta))
                {
                } else if self.overlay.drawer
                    || self.overlay.grab.is_some()
                    || self.chrome_menu.is_some()
                {
                    return None;
                } else if !horizontal && self.view.zoom() > 1.0 {
                    self.transform_view(hwnd, (0.0, 0.0), (0.0, delta as f32 * 0.55), 1.0);
                } else if let Some(step) = self.wheel.push(
                    unsafe { GetMessageTime() } as u32,
                    horizontal,
                    if horizontal { delta } else { -delta },
                ) {
                    self.turn_by_gesture(hwnd, step);
                }
            }
            WM_LBUTTONDOWN => self.mouse_down(hwnd, point_from_mouse(lp)),
            WM_MBUTTONDOWN | WM_MBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP if self.organizer_open() => {},
            WM_MBUTTONDOWN | WM_MBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
                if self.document_aux_contact(hwnd, msg, point_from_mouse(lp)) => {}
            WM_MBUTTONDOWN if self.view.zoom() > 1.0 && !self.ink.is_drawing() => {
                self.interrupt_zoom(hwnd);
                self.mouse_pan = Some(point_from_mouse(lp));
                unsafe {
                    SetCapture(hwnd);
                }
            }
            WM_MOUSEMOVE if self.document_contact(hwnd, WM_POINTERUPDATE, MOUSE, point_from_mouse(lp)) => {},
            WM_MOUSEMOVE if self.mouse_pan.is_some() => {
                let at = point_from_mouse(lp);
                if let Some(before) = self.mouse_pan.replace(at) {
                    self.transform_view(
                        hwnd,
                        (before.x as f32, before.y as f32),
                        (at.x as f32, at.y as f32),
                        1.0,
                    );
                }
            }
            WM_MBUTTONUP if self.mouse_pan.take().is_some() => {
                let _ = unsafe { ReleaseCapture() };
            }
            WM_MOUSEMOVE | WM_LBUTTONUP
                if self.browse_contact(hwnd, if msg == WM_LBUTTONUP { WM_POINTERUP } else { WM_POINTERUPDATE }, MOUSE, point_from_mouse(lp)) =>
            {
                if msg == WM_LBUTTONUP { let _ = unsafe { ReleaseCapture() }; }
            }
            WM_MOUSEMOVE | WM_LBUTTONUP
                if self.overlay.grab.is_some_and(|grab| grab.id == MOUSE) =>
            {
                let pointer_msg = if msg == WM_LBUTTONUP {
                    WM_POINTERUP
                } else {
                    WM_POINTERUPDATE
                };
                self.overlay_input(hwnd, pointer_msg, MOUSE, point_from_mouse(lp));
                if msg == WM_LBUTTONUP {
                    let _ = unsafe { ReleaseCapture() };
                }
            }
            WM_MOUSEMOVE if self.radial.grabbed(MOUSE) => {
                self.radial_input(hwnd, WM_POINTERUPDATE, MOUSE, point_from_mouse(lp));
            }
            WM_MOUSEMOVE if self.ink.has_contact(MOUSE) => {
                if let Some(area) = self.page_area(hwnd) {
                    self.ink.mouse_update(area, point_from_mouse(lp));
                    self.repaint_ink(hwnd, area);
                }
            }
            WM_LBUTTONUP => {
                let point = point_from_mouse(lp);
                if self.chrome_contact(hwnd, WM_POINTERUP, MOUSE, point) {
                    let _ = unsafe { ReleaseCapture() };
                } else if self.radial.grabbed(MOUSE) {
                    self.radial_input(hwnd, WM_POINTERUP, MOUSE, point_from_mouse(lp));
                    let _ = unsafe { ReleaseCapture() };
                } else if self.ink.has_contact(MOUSE) {
                    if let Some(area) = self.page_area(hwnd) {
                        self.ink.mouse_update(area, point_from_mouse(lp));
                        self.repaint_ink(hwnd, area);
                    }
                    self.complete_ink_contact(hwnd);
                    let _ = unsafe { ReleaseCapture() };
                } else {
                    self.click(hwnd, point_from_mouse(lp));
                }
            }
            WM_CAPTURECHANGED if self.ink.has_contact(MOUSE) => {
                self.ink.cancel_contact();
                self.schedule_ink_save(hwnd);
            }
            WM_CAPTURECHANGED => {
                self.browse_cancel(MOUSE);
                self.cancel_document_contact(hwnd, MOUSE);
                self.cancel_document_aux_contact();
                self.cancel_chrome_press(MOUSE);
                if self.radial.cancel(MOUSE) {
                    repaint(hwnd);
                }
                self.cancel_overlay(hwnd, MOUSE);
                self.mouse_pan = None;
            }
            WM_POINTERENTER | WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
                if !self.pointer_message(hwnd, msg, (wp.0 & 0xffff) as u32) {
                    return None;
                }
            }
            WM_KILLFOCUS => {
                self.wheel = PageWheel::default();
                if let Some(trackpad) = &mut self.trackpad {
                    trackpad.cancel();
                }
                return None;
            }
            WM_POINTERCAPTURECHANGED => {
                let id = (wp.0 & 0xffff) as u32;
                self.browse_cancel(id);
                self.cancel_document_contact(hwnd, id);
                self.cancel_chrome_press(id);
                if self.ink.has_contact(id) {
                    self.ink.cancel_contact();
                    self.schedule_ink_save(hwnd);
                }
                if self.radial.cancel(id) {
                    repaint(hwnd);
                }
                self.cancel_overlay(hwnd, id);
                if self.touch.cancel(id) {
                    self.release_page_drag(hwnd);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn open(&mut self, hwnd: HWND, files: Vec<PathBuf>, concert: bool) {
        if concert {
            self.open_entries(hwnd, files.into_iter().map(ScoreEntry::Whole).collect(), true);
        } else {
            self.add_documents(hwnd, files.into_iter()
                .map(|path| sessions::document(vec![ScoreEntry::Whole(path)], false)).collect());
        }
    }

    fn open_entries(&mut self, hwnd: HWND, files: Vec<ScoreEntry>, concert: bool) {
        if !files.is_empty() {
            self.add_documents(hwnd, vec![sessions::document(files, concert)]);
        }
    }

    fn forget_published_pdfs(&mut self, paths: &[PathBuf]) {
        self.retained_pdfs.retain(|_, retained| !paths.contains(&retained.source.path));
    }

    fn reload_entries(&mut self, hwnd: HWND, entries: Vec<ScoreEntry>, page: u32) {
        let concert = self.concert;
        let view = self.view;
        if self.load_entries(hwnd, entries.clone(), concert, Some(page), view)
            && let Some(active) = self.workspace.tabs.get_mut(self.workspace.active)
        {
            *active = ResumeSession { entries, page, concert, view, label: active.label.clone(),
                setlist_id: active.setlist_id.clone(), setlist_position: None };
        }
    }

    fn load_entries(&mut self, hwnd: HWND, files: Vec<ScoreEntry>, concert: bool, page: Option<u32>, view: View) -> bool {
        if files.is_empty() { return false; }
        if !self.reset_document(hwnd, concert, true) { return false; }
        self.resume_page = page;
        self.view = view.checked();
        self.status = tr!("Apertura degli spartiti…", "Opening scores…").into();
        let retained: Vec<_> = files.iter().map(|entry|
            entry.pdf_path().and_then(|path| self.retained_pdfs.get(&sessions::path_key(path)).cloned())).collect();
        let request = if retained.iter().any(Option::is_some) {
            Request::Reopen(self.session, files, retained)
        } else { Request::Open(self.session, files) };
        if self.requests.as_ref().is_none_or(|worker| worker.send(request).is_err())
        {
            self.scene_transition = None;
            self.radial.finish_document_load();
            self.hide_utilities(hwnd);
            self.status = tr!(
                "Il motore PDF non è disponibile.",
                "The PDF engine is unavailable."
            )
            .into();
            repaint(hwnd);
            return false;
        }
        repaint(hwnd);
        true
    }

    fn reset_document(&mut self, hwnd: HWND, concert: bool, switching: bool) -> bool {
        self.ink.cancel_contact();
        if !self.save_ink(hwnd) {
            return false;
        }
        let keep_chrome = switching && self.reader_chrome_visible() && !self.page_grid_open();
        self.radial.begin_document_load(keep_chrome);
        self.scene_transition = None;
        self.annotation_marks.clear();
        self.appearance_changes.clear();
        self.annotations_hidden = false;
        self.session += 1;
        self.resume_page = None;
        self.concert = concert;
        if self.fullscreen.is_none() {
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
        self.total = 0;
        self.selected = 0;
        self.view = View::default();
        self.view_moving = false;
        self.zoom_animation = None;
        self.touch = Touch::default();
        self.wheel = PageWheel::default();
        self.desired = None;
        self.visible = None;
        self.page_surface = None;
        self.parked_motion_surface = None;
        self.prepared_neighbors.clear();
        let _ = unsafe { KillTimer(Some(hwnd), PAGE_PREPARE_TIMER) };
        self.page_drag = None;
        self.page_animation = None;
        self.page_direction = 1;
        self.last_turn_request = None;
        self.rapid_turn = false;
        self.ink_preview_damage = None;
        self.animate_next_turn = false;
        self.cache.clear();
        self.queued.clear();
        self.scores.clear();
        self.reset_bookmark_state(hwnd);
        self.ink = Ink::default();
        self.recovered_page = false;
        self.overlay.dismiss_drawer();
        self.pending_drawer = None;
        self.drawer_tool = None;
        self.chrome_menu = None;
        self.chrome_visual = None;
        self.overlay.popup_open = false;
        self.overlay.popup_opacity = 0.0;
        self.reset_thumbnails();
        let _ = unsafe { KillTimer(Some(hwnd), THUMBNAIL_WARMUP_TIMER) };
        if !keep_chrome { self.hide_utilities(hwnd); }
        self.animate(hwnd);
        self.status.clear();
        true
    }

    fn resume_snapshot(&self) -> Option<ResumeSession> {
        let entries = self.scores.iter().map(|score| score.entry.clone()).collect::<Vec<_>>();
        if entries.is_empty() { return None; }
        let page = self.visible.as_ref().map_or(self.selected, |(key, _)| key.index);
        let tab = self.workspace.tabs.get(self.workspace.active);
        let label = tab.and_then(|tab| tab.label.clone());
        let setlist_id = tab.and_then(|tab| tab.setlist_id.clone());
        let setlist_position = self.concert.then(|| self.scores.iter().enumerate().rev()
            .find(|(_, score)| score.first_page <= page)
            .map(|(entry, score)| crate::data::SetlistPosition { entry, pdf_page: score.pdf_page(page) })).flatten();
        Some(ResumeSession { entries, page, concert: self.concert, view: self.view, label, setlist_id, setlist_position })
    }

    fn finish_close_with_recovery(&mut self, hwnd: HWND, target: drafts::CloseTarget,
        detached: &[(PathBuf, Option<PathBuf>)], decision: drafts::SessionOnClose,
    ) {
        self.save_reading_position(hwnd);
        if let Some(store) = &self.store {
            let session = if decision.keep {
                self.workspace_snapshot().and_then(|session| drafts::replace_detached_entries(session, detached))
            } else if !self.editing_saved_session {
                // Don't erase an independent previous session merely because this one is forgotten.
                self.workspace.previous.clone()
            } else {
                None
            };
            if let Err(error) = store.save_workspace(session.as_ref())
                .and_then(|_| store.save_recovery_workspace(None))
            {
                self.show_error(hwnd, &trf!("Impossibile memorizzare la sessione: {error}",
                    "Couldn't remember the session: {error}"));
                return;
            }
        }
        if decision.remember {
            use crate::data::CloseSessionBehavior as Behavior;
            let close_session_behavior = if decision.keep { Behavior::Keep } else { Behavior::Forget };
            if !self.commit_settings(hwnd, Settings { close_session_behavior, ..self.settings }) {
                // The workspace was already stored successfully; still close as requested,
                // but don't let a failed preference write go unnoticed.
                crate::dialog::message(hwnd, "ScoreDraw",
                    tr!("Non è stato possibile ricordare la scelta per le prossime chiusure.",
                        "The choice couldn't be remembered for future exits."),
                    MB_OK | MB_ICONWARNING);
            }
        }
        self.open_store_on_exit = matches!(target, drafts::CloseTarget::StoreUpdate);
        if unsafe { DestroyWindow(hwnd) }.is_err() { self.open_store_on_exit = false; }
    }

    fn go_workspace_home(&mut self, hwnd: HWND) {
        if self.workspace.tabs.is_empty() || self.showing_workspace_home || self.tab_mutation_blocked() { return; }
        self.remember_tab();
        self.save_reading_position(hwnd);
        if !self.reset_document(hwnd, false, false) { return; }
        self.showing_workspace_home = true;
        if let Some(worker) = &self.requests { let _ = worker.send(Request::Close(self.session)); }
        self.stop_audio_panels();
        if self.fullscreen.is_some() { self.toggle_fullscreen(hwnd); }
        self.reveal_scene(hwnd);
        repaint(hwnd);
    }

    fn can_close_current_document(&self) -> bool {
        !self.showing_workspace_home
            && (!self.workspace.tabs.is_empty() || self.total > 0)
            && !self.tab_mutation_blocked()
    }

    fn close_document(&mut self, hwnd: HWND) {
        if !self.can_close_current_document() { return; }
        if self.workspace.tabs.is_empty() {
            self.close_clean_document(hwnd);
            return;
        }
        self.close_tab(hwnd, self.workspace.active);
    }

    fn tab_mutation_blocked(&self) -> bool {
        self.organizer_open() || self.exporting.is_some() || self.annotation_job.is_some() || self.close_batch.is_some()
            || self.close_after_save.is_some() || self.close_document_after_save.is_some()
    }

    fn close_tab(&mut self, hwnd: HWND, index: usize) {
        if index < self.workspace.tabs.len() && !self.tab_mutation_blocked() {
            let _ = unsafe { PostMessageW(Some(hwnd), drafts::CLOSE, WPARAM(index + 2), LPARAM(0)) };
        }
    }

    fn close_clean_tab(&mut self, hwnd: HWND, index: usize) {
        if index >= self.workspace.tabs.len() { return; }
        if index == self.workspace.active && (!self.showing_workspace_home || self.workspace.tabs.len() == 1) {
            self.close_clean_document(hwnd);
        } else {
            let closed = self.workspace.tabs.remove(index);
            if index < self.workspace.active { self.workspace.active -= 1; }
            self.workspace.active = self.workspace.active.min(self.workspace.tabs.len().saturating_sub(1));
            self.reveal_document_tab(hwnd);
            self.persist_closed_tab(hwnd, &closed);
            repaint(hwnd);
        }
    }

    fn close_clean_document(&mut self, hwnd: HWND) {
        if self.discard_active_tab(hwnd) { return; }
        if self.reset_document(hwnd, false, false) {
            let closed = self.workspace.tabs.pop();
            self.workspace.active = 0;
            self.showing_workspace_home = false;
            if let Some(closed) = closed {
                self.persist_closed_tab(hwnd, &closed);
            } else {
                self.persist_tab_order(hwnd);
            }
            self.live_checkpoint = None;
            if let Some(store) = &self.store { let _ = store.save_recovery_workspace(None); }
            if let Some(worker) = &self.requests {
                let _ = worker.send(Request::Close(self.session));
            }
            self.stop_audio_panels();
            if self.fullscreen.is_some() {
                self.toggle_fullscreen(hwnd);
            }
            self.reveal_scene(hwnd);
            repaint(hwnd);
        }
    }

    fn stop_audio_panels(&mut self) {
        for slot in 0..2 {
            self.overlay.dismiss_audio(slot);
            self.sound.stop(slot);
        }
        self.tempo_taps.clear();
    }

    fn receive(&mut self, hwnd: HWND) {
        let mut changed = false;
        while let Some(response) = self.responses.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match response {
                Response::Opened(session, scores, total) if session == self.session => {
                    for score in &scores {
                        if let (Some(retained), Some(path)) = (&score.retained, score.entry.pdf_path()) {
                            self.retained_pdfs.insert(sessions::path_key(path), retained.clone());
                        }
                    }
                    self.scores = scores;
                    self.total = total;
                    let resume = self.resume_page.take();
                    let physical = resume.and_then(|_| self.workspace.tabs.get(self.workspace.active))
                        .and_then(|tab| tab.setlist_position)
                        .and_then(|position| sessions::resolve_setlist_position(position, &self.scores));
                    self.selected = physical.or(resume).unwrap_or(0).min(total.saturating_sub(1));
                    self.status.clear();
                    if self.concert {
                        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED) };
                    }
                    self.refresh(hwnd);
                }
                Response::Preview(key, frame)
                    if self.desired == Some(key)
                        && self.queued.contains(&key)
                        && self.visible.is_none() && !self.appearance_changes.contains_key(&key.index) =>
                {
                    self.present(hwnd, key, frame);
                    changed = true;
                }
                Response::OwnedAnnotations(key, marks) if key.session == self.session => {
                    self.annotation_marks.insert(key.index, marks);
                }
                Response::Thumbnail(key, frame) => self.thumbnail(hwnd, key, frame),
                Response::AppearanceRendered(key, rev, result)
                    if key.session == self.session
                        && self.appearance_changes.get(&key.index).is_some_and(|(expected,_)| *expected == rev) => {
                    self.queued.retain(|queued| *queued != key);
                    match result {
                        Ok(frame) => {
                            self.cache.insert(key, frame.clone());
                            if self.desired == Some(key) {
                                if self.ink.is_drawing() { self.defer_view_refresh(hwnd); }
                                else { self.present(hwnd, key, frame); changed = true; }
                            }
                        }
                        Err(error) => self.notify(hwnd, trf!("Impossibile aggiornare l’aspetto PDF: {error}",
                            "Couldn't update the PDF appearance: {error}")),
                    }
                }
                Response::Rendered(key, frame) if self.queued.contains(&key)
                    && !self.appearance_changes.contains_key(&key.index) => {
                    self.queued.retain(|queued| *queued != key);
                    self.cache.insert(key, frame.clone());
                    if key.index.abs_diff(self.selected) <= 2 {
                        self.schedule_neighbor(hwnd);
                    }
                    changed |= self.page_drag.as_ref().and_then(|drag| drag.neighbor) == Some(key.index);
                    if self.desired == Some(key) {
                        if self.editable_frame().is_some()
                            && (self.view_moving || self.ink.is_drawing())
                        {
                            self.defer_view_refresh(hwnd);
                        } else {
                            self.present(hwnd, key, frame);
                            changed = true;
                        }
                    }
                }
                Response::OpenError(session, error) if session == self.session => {
                    self.scene_transition = None;
                    self.stop_audio_panels();
                    self.status.clear();
                    self.resume_page = None;
                    self.concert = false;
                    if self.fullscreen.is_some() {
                        self.toggle_fullscreen(hwnd);
                    }
                    if self.session == session {
                        self.radial.finish_document_load();
                        self.hide_utilities(hwnd);
                    }
                    self.show_error(hwnd, &error);
                    changed = true;
                }
                Response::RenderError(key, error) => {
                    self.queued.retain(|queued| *queued != key);
                    if self.desired == Some(key) {
                        self.release_page_drag(hwnd);
                        if self
                            .visible
                            .as_ref()
                            .is_some_and(|(visible, _)| visible.index == key.index)
                        {
                            self.status = tr!(
                                "Definizione completa non disponibile.",
                                "Full text unavailable."
                            )
                            .into();
                        } else {
                            self.scene_transition = None;
                            if self.visible.is_none() {
                                self.radial.finish_document_load();
                                self.hide_utilities(hwnd);
                            }
                            self.status =
                                tr!("Pagina non disponibile.", "Page unavailable.").into();
                            self.show_error(hwnd, &error);
                        }
                        changed = true;
                    }
                }
                Response::Unavailable(error) => {
                    self.scene_transition = None;
                    self.radial.finish_document_load();
                    if self.visible.is_none() { self.hide_utilities(hwnd); }
                    self.status = tr!(
                        "Il motore PDF non è disponibile.",
                        "The PDF engine is unavailable."
                    )
                    .into();
                    self.show_error(hwnd, &error);
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            repaint(hwnd);
        }
    }

    fn refresh(&mut self, hwnd: HWND) {
        if self.organizer_busy() || self.total == 0 {
            return;
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if layout.viewport.right <= layout.viewport.left
            || layout.viewport.bottom <= layout.viewport.top
        {
            return;
        }
        let base = PageKey {
            session: self.session,
            index: self.selected,
            width: self.page_raster_dimension(layout.viewport.right - layout.viewport.left),
            height: self.page_raster_dimension(layout.viewport.bottom - layout.viewport.top),
        };
        let zoom = self.view.zoom();
        // Cap the current page raster independently from the fit-sized neighbors.
        let key = PageKey {
            width: ((base.width as f32 * zoom) as u32).min(3200),
            height: ((base.height as f32 * zoom) as u32).min(3200),
            ..base
        };
        self.desired = Some(key);
        if let Some(frame) = self.cache.get(&key) {
            self.present(hwnd, key, frame.clone());
        } else if self
            .visible
            .as_ref()
            .is_none_or(|(visible, _)| visible.index != key.index)
        {
            self.status = tr!("Caricamento pagina…", "Loading page…").into();
        }
        let mut neighbors = render_queue::render_plan(key, base, self.total, &self.scores, self.page_direction);
        self.cache.retain(|page, frame| {
            neighbors.contains(page)
                // Keep the fit-size render already in memory while zoomed.
                // Returning to this page or zooming out need not re-render the PDF.
                || (*page == base && frame.pixels.len() <= 24 * 1024 * 1024)
        });
        self.prepared_neighbors.retain(|page, _| neighbors.contains(page) && page.index != key.index);
        neighbors.retain(|page| !self.cache.contains_key(page));
        if neighbors != self.queued {
            self.queued = neighbors;
            if let Some(worker) = &self.requests
                && worker
                    .send(Request::Render {
                        first_page_preview: self.visible.is_none()
                            && self.queued.first() == Some(&key),
                        pages: self.queued.clone(),
                    })
                    .is_err()
            {
                self.status = tr!(
                    "Il motore PDF non è disponibile.",
                    "The PDF engine is unavailable."
                )
                .into();
            }
        }
        repaint(hwnd);
    }

    fn turn(&mut self, hwnd: HWND, step: i32) {
        let next = self.selected.saturating_add_signed(step);
        self.navigate(hwnd, next, true);
    }

    fn turn_by_gesture(&mut self, hwnd: HWND, step: i32) {
        let next = self.selected.saturating_add_signed(step);
        self.navigate(hwnd, next, true);
    }

    fn go_to(&mut self, hwnd: HWND, next: u32) {
        self.navigate(hwnd, next, false);
    }

    fn navigate(&mut self, hwnd: HWND, next: u32, animated: bool) {
        if self.organizer_open() { return; }
        // In-place publication waits for the page saver. Do not bind a new
        // physical page (which may itself restore a backup draft) during it.
        if self.original_export { return; }
        if next < self.total && next != self.selected {
            if animated && let Some(probe) = &mut self.turn_probe {
                probe.begin(next, self.page_drag.is_some(),
                    self.cache.keys().any(|key| key.index == next),
                    self.prepared_neighbors.keys().any(|key| key.index == next));
            }
            self.ink.cancel_contact();
            if !self.save_ink(hwnd) {
                return;
            }
            if !self.page_grid_open() {
                self.cancel_thumbnails();
            }
            self.page_direction = if next > self.selected { 1 } else { -1 };
            let now = Instant::now();
            self.rapid_turn = animated && self.last_turn_request.is_some_and(|last| {
                now.duration_since(last) < Duration::from_millis(270)
            });
            self.last_turn_request = animated.then_some(now);
            self.selected = next;
            self.animate_next_turn = animated && !self.view_moving;
            self.page_animation = None;
            self.view = View::default();
            self.view_moving = false;
            self.zoom_animation = None;
            self.sync_bookmarks_for_score(hwnd);
            self.refresh(hwnd);
        }
    }

    fn present(&mut self, hwnd: HWND, key: PageKey, frame: Arc<Frame>) {
        let previous = self
            .visible
            .as_ref()
            .map(|(key, _)| (key.session, key.index));
        let new_scene = starts_new_scene(previous, key);
        if previous != Some((key.session, key.index)) {
            self.parked_motion_surface = None;
            self.schedule_thumbnail_warmup(hwnd);
            self.ink.cancel_contact();
            if !self.save_ink(hwnd) {
                return;
            }
            let drag_start = self.page_drag.take().map_or(0, |drag| drag.dx.abs());
            if std::mem::take(&mut self.animate_next_turn)
                && !new_scene
                && let Some((session, index)) = previous
                && session == key.session
                && let Some((_, frame)) = &self.visible
                && self.page_surface.as_ref().is_some_and(|page| {
                    Arc::ptr_eq(&page.frame, frame)
                        && page.ink_version == Some(self.ink.layer_version())
                })
                && let Some(page) = self.page_surface.take()
            {
                self.page_animation = Some(PageAnimation {
                    outgoing: page.composite.unwrap_or(page.raster),
                    clip: page.clip,
                    forward: key.index > index,
                    distance: drag_start,
                    rapid: self.rapid_turn,
                    viewport: Layout::new(hwnd, self.fullscreen.is_some()).viewport,
                    started: None,
                });
            }
            let score = self
                .scores
                .iter()
                .rev()
                .find(|score| score.first_page <= key.index);
            let path = self.store.as_ref().zip(score).and_then(|(store, score)| {
                score.source.as_ref().map(|source| store.page_path(source, score.pdf_page(key.index)))
            });
            if let Some((score, source)) = score.and_then(|score| score.source.as_ref().map(|source| (score, source))) {
                let position = ReadingPosition {
                    path: source.path.clone(),
                    page: score.pdf_page(key.index),
                };
                if self.recent.first() != Some(&position) {
                    position.move_to_front(&mut self.recent);
                    self.reading_dirty = true;
                    unsafe { SetTimer(Some(hwnd), READING_SAVE_TIMER, 750, None) };
                }
            }
            self.recovered_page = false;
            if let Some(prepared) = self.prepared_neighbors.remove(&key)
                && Arc::ptr_eq(&prepared.surface.frame, &frame)
            {
                self.page_surface = Some(prepared.surface);
                self.ink = prepared.ink;
                self.recovered_page = prepared.recovered;
            } else if let Some(saver) = &self.saver {
                match self.ink.bind_with_import(path, saver, self.annotation_marks.get(&key.index).map_or(&[], |m| m.as_slice())) {
                    Ok(recovered) => self.recovered_page = recovered,
                    Err(error) => self.show_error(
                        hwnd,
                        &trf!(
                            "Impossibile aprire le annotazioni della pagina. {error}",
                            "Couldn’t open the annotations for this page. {error}"
                        ),
                    ),
                }
            }
        }
        self.ink.set_hidden(self.annotations_hidden);
        self.visible = Some((key, frame));
        if previous != Some((key.session, key.index)) { self.sync_appearance(hwnd); if self.recovered_page { self.save_ink(hwnd); } }
        if previous.is_none() {
            if !self.radial.showing_during_load() { self.reveal_utilities(hwnd); }
            let layout = Layout::new(hwnd, self.fullscreen.is_some());
            let obstacles = self.radial_obstacles(&layout);
            self.radial.present_document(layout.viewport, layout.scale, &obstacles);
        }
        if new_scene {
            self.page_animation = None;
            if !self.startup_pending { self.reveal_scene(hwnd); }
        }
        if self.scene_transition.is_none() {
            self.radial.finish_document_load();
        }
        self.status.clear();
        if previous != Some((key.session, key.index)) {
            self.schedule_neighbor(hwnd);
        }
    }

    fn schedule_neighbor(&self, hwnd: HWND) {
        unsafe { SetTimer(Some(hwnd), PAGE_PREPARE_TIMER, 45, None) };
    }

    fn prepare_neighbor(&mut self, hwnd: HWND) {
        let _ = unsafe { KillTimer(Some(hwnd), PAGE_PREPARE_TIMER) };
        if self.editable_frame().is_none() || self.page_grid_open() { return; }
        if self.ink.is_drawing() || self.view_moving || self.page_animation.is_some() || self.page_drag.is_some() {
            self.schedule_neighbor(hwnd);
            return;
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let direction = if self.page_direction < 0 { -1 } else { 1 };
        let candidate = [direction, -direction, direction * 2]
            .map(|offset| self.selected.checked_add_signed(offset))
            .into_iter().flatten().find_map(|index| {
                let key = PageKey { session: self.session, index,
                    width: self.page_raster_dimension(layout.viewport.right - layout.viewport.left),
                    height: self.page_raster_dimension(layout.viewport.bottom - layout.viewport.top) };
                (!self.prepared_neighbors.contains_key(&key))
                    .then(|| self.cache.get(&key).map(|frame| (key, frame.clone()))).flatten()
            });
        let Some((key, frame)) = candidate else { return };
        let mut ink = Ink::default();
        let mut recovered = false;
        if let (Some(store), Some(saver), Some(score)) = (
            &self.store, &self.saver,
            self.scores.iter().rev().find(|score| score.first_page <= key.index),
        ) {
            let Ok(result) = ink.bind_with_import(score.source.as_ref().map(|source| store.page_path(source, score.pdf_page(key.index))), saver,
                self.annotation_marks.get(&key.index).map_or(&[], |m| m.as_slice()))
                else { return };
            recovered = result;
        }
        ink.set_hidden(self.annotations_hidden);
        let bounds = View::default().bounds(fit(&frame, layout.viewport), layout.viewport);
        let Some(clip) = intersect(bounds, layout.viewport) else { return };
        let target = unsafe { GetDC(Some(hwnd)) };
        if target.is_invalid() { return; }
        let surface = PageSurface::new(target, frame, bounds, clip, None).map(|mut surface| {
            surface.update_marks(target, &ink);
            if let Some(renderer) = &mut self.direct2d {
                renderer.warm_surface(surface.composite.as_ref().unwrap_or(&surface.raster));
            }
            surface
        });
        unsafe { ReleaseDC(Some(hwnd), target) };
        if let Some(surface) = surface {
            self.prepared_neighbors.insert(key, PreparedPage { surface, ink, recovered });
            self.schedule_neighbor(hwnd);
        }
    }

    fn save_reading_position(&mut self, hwnd: HWND) {
        let _ = unsafe { KillTimer(Some(hwnd), READING_SAVE_TIMER) };
        if self.reading_dirty
            && let Some(store) = &self.store
            && store.save_recent(&self.recent).is_ok()
        {
            self.reading_dirty = false;
        }
        self.checkpoint_workspace();
    }

    fn invalidate_saved_ink_aliases(&mut self) -> bool {
        let Some(path) = self.ink.path() else { return false };
        let before = self.prepared_neighbors.len();
        // Another setlist entry can refer to the same physical page. Its
        // snapshot needs replacing, but unrelated prepared pages are still valid.
        self.prepared_neighbors.retain(|_, page| page.ink.path() != Some(path));
        self.prepared_neighbors.len() != before
    }

    fn appearance_aliases(&self, index: u32) -> Vec<u32> {
        let Some(current) = self.scores.iter().find(|score| score.first_page <= index && index - score.first_page < score.count)
            else { return vec![index] };
        let Some(source) = current.source.as_ref() else { return vec![index] };
        let page = current.pdf_page(index);
        self.scores.iter().filter(|score| score.source.as_ref() == Some(source))
            .filter_map(|score| score.index(page)).collect()
    }
    fn sync_appearance(&mut self, hwnd: HWND) {
        let Some(visible) = self.visible.as_ref().map(|(key,_)| *key) else { return; };
        let key = self.desired.filter(|key| key.index == visible.index).unwrap_or(visible);
        let Some(original) = self.annotation_marks.get(&key.index).cloned() else { return; };
        if !original.iter().any(|mark| mark.appearance_info().is_some()) { return; }
        let edits = self.ink.appearance_edits(&original);
        if self.appearance_changes.get(&key.index).map(|(_,old)| old.as_slice()).unwrap_or_default() == edits {
            return;
        }
        let Some(worker) = &self.requests else { return; };
        self.appearance_revision = self.appearance_revision.wrapping_add(1);
        let revision = self.appearance_revision;
        let aliases = self.appearance_aliases(key.index);
        if worker.send(Request::Appearance(key, revision, edits.clone(), aliases.clone())).is_err() { return; }
        for alias in &aliases { self.appearance_changes.insert(*alias, (revision, edits.clone())); self.annotation_marks.entry(*alias).or_insert_with(|| original.clone()); }
        self.cache.retain(|old,_| !aliases.contains(&old.index));
        self.prepared_neighbors.retain(|old,_| !aliases.contains(&old.index));
        repaint(hwnd);
    }

    fn save_ink(&mut self, hwnd: HWND) -> bool {
        self.mark_pdf_dirty(hwnd);
        if self.ink.has_unsaved() { self.sync_appearance(hwnd); }
        if self.ink.has_unsaved() && self.invalidate_saved_ink_aliases() {
            self.schedule_neighbor(hwnd);
        }
        if std::mem::take(&mut self.ink_save_pending) {
            let _ = unsafe { KillTimer(Some(hwnd), INK_SAVE_TIMER) };
        }
        if let Some(saver) = &self.saver
            && let Err(error) = self.ink.save(saver)
        {
            self.show_error(
                hwnd,
                &trf!(
                    "Impossibile salvare le annotazioni: {error}",
                    "Couldn’t save annotations: {error}"
                ),
            );
            return false;
        }
        true
    }

    fn schedule_ink_save(&mut self, hwnd: HWND) {
        self.mark_pdf_dirty(hwnd);
        if self.ink_save_pending || !self.ink.has_unsaved() {
            return;
        }
        self.ink_save_pending =
            unsafe { SetTimer(Some(hwnd), INK_SAVE_TIMER, INK_SAVE_MS, None) } != 0;
        if !self.ink_save_pending {
            self.save_ink(hwnd);
        }
    }

    fn complete_ink_contact(&mut self, hwnd: HWND) {
        let editing = (self.ink.can_undo(), self.ink.can_redo());
        if self.ink.complete_contact() {
            self.enter_selection(hwnd);
            repaint(hwnd);
        }
        if self.overlay.utilities && editing != (self.ink.can_undo(), self.ink.can_redo()) {
            self.repaint_utilities(hwnd);
        }
        self.schedule_ink_save(hwnd);
    }

    fn enter_selection(&mut self, hwnd: HWND) {
        self.tool = Tool::Select;
        if self.overlay.drawer && self.overlay.sheet == Some(Sheet::Style) {
            self.close_drawer(hwnd);
        }
    }

    fn undo_ink(&mut self, hwnd: HWND) {
        if !self.can_undo() {
            return;
        }
        self.ink.undo();
        self.save_ink(hwnd);
        repaint(hwnd);
    }

    fn can_undo(&self) -> bool {
        self.editable_frame().is_some() && self.ink.can_undo()
    }

    fn can_redo(&self) -> bool {
        self.editable_frame().is_some() && self.ink.can_redo()
    }

    fn can_finalize(&self) -> bool {
        self.editable_frame().is_some() && self.exporting.is_none()
            && !self.current_score().is_some_and(|score| score.source.is_none())
    }

    fn can_delete_shape(&self) -> bool {
        self.tool == Tool::Select
            && self.editable_frame().is_some()
            && self.ink.has_selected_shape()
    }

    fn delete_shape(&mut self, hwnd: HWND) {
        if self.can_delete_shape()
            && let Some(area) = self.page_area(hwnd)
            && self.ink.delete_selected_shape()
        {
            self.save_ink(hwnd);
            self.repaint_ink(hwnd, area);
        }
    }

    fn redo_ink(&mut self, hwnd: HWND) {
        if !self.can_redo() {
            return;
        }
        self.ink.redo();
        self.save_ink(hwnd);
        repaint(hwnd);
    }

    fn save_status(&self) -> SaveStatus {
        self.saver.as_ref().map(Saver::status).unwrap_or_default()
    }

    fn retry_save(&self, hwnd: HWND) -> bool {
        if let Some(saver) = &self.saver
            && let Err(error) = saver.retry()
        {
            self.show_error(
                hwnd,
                &trf!(
                    "Impossibile riprovare il salvataggio. {error}",
                    "Couldn’t retry saving. {error}"
                ),
            );
            return false;
        }
        repaint(hwnd);
        true
    }

    fn show_recovery(&self, hwnd: HWND, paths: &[PathBuf]) {
        let files = paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        self.show_error(hwnd, &trf!("Un’altra istanza ha salvato alcune pagine. Le tue modifiche si trovano nei file di recupero.\n\n{files}", "Another instance saved some pages. Your changes are in the recovery files.\n\n{files}"));
    }

    fn editable_frame(&self) -> Option<&Frame> {
        if self.original_export {
            return None;
        }
        let (key, frame) = self.visible.as_ref()?;
        (key.session == self.session && key.index == self.selected).then_some(frame.as_ref())
    }

    fn page_area(&self, hwnd: HWND) -> Option<RECT> {
        if self.current_score().is_some_and(|score| score.source.is_none()) { return None; }
        let frame = self.editable_frame()?;
        let viewport = Layout::new(hwnd, self.fullscreen.is_some()).viewport;
        Some(self.view.bounds(fit(frame, viewport), viewport))
    }

    fn repaint_ink(&mut self, hwnd: HWND, area: RECT) {
        let viewport = Layout::new(hwnd, self.fullscreen.is_some()).viewport;
        if let Some(damage) = self.ink.take_damage(area, viewport) {
            if self.ink.is_drawing() && self.animation.is_some() {
                self.ink_preview_damage = Some(self.ink_preview_damage.map_or(damage, |previous| union(previous, damage)));
                self.animate(hwnd);
            } else {
                repaint_rect(hwnd, damage);
            }
        }
    }

    fn reveal_scene(&mut self, hwnd: HWND) {
        // Query only on a scene change, never during pointer or page rendering.
        let mut enabled = windows::core::BOOL(0);
        let allowed = !hwnd.0.is_null() && unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0,
                Some((&raw mut enabled).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
        }.is_ok() && enabled.as_bool();
        self.scene_transition = allowed.then_some(SceneTransition { started: None });
        if allowed {
            // A reentrant WM_PAINT may validate the initial damage before the
            // Reader can draw it. Start the clock even before presentation.
            repaint_rect(hwnd, Layout::new(hwnd, self.fullscreen.is_some()).viewport);
            self.animate(hwnd);
        }
    }

    fn draw_scene_transition(&self, dc: HDC, layout: &Layout, damage: RECT) {
        let Some(scene) = self.scene_transition else { return };
        let opacity = scene.opacity();
        if opacity != 0 && let Some(clip) = intersect(layout.viewport, damage)
            && let Some(canvas) = Canvas::new(dc)
        {
            // One translucent rectangle over the already-rendered scene. No readback,
            // full-window snapshots, or second page render on either paint backend.
            canvas.rectangle(clip.left as f32, clip.top as f32,
                (clip.right - clip.left) as f32, (clip.bottom - clip.top) as f32,
                canvas::argb(BACKGROUND, opacity));
        }
    }

    fn animate(&self, hwnd: HWND) {
        if let Some(clock) = &self.animation {
            if clock.start() {
                unsafe { SetTimer(Some(hwnd), RADIAL_TIMER, animation::WATCHDOG_MS, None) };
            }
        } else {
            unsafe { SetTimer(Some(hwnd), RADIAL_TIMER, 16, None) };
        }
    }

    fn animate_frame(&mut self, hwnd: HWND) -> bool {
        if let Some(damage) = self.ink_preview_damage.take() {
            repaint_rect(hwnd, damage);
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let (bounds, scale) = self.radial_area(&layout);
        // A click or resize can cancel the dissolve before its final frame.
        // Release the pinned geometry as soon as the live page is ready again.
        if self.visible.is_some() && self.scene_transition.is_none() {
            self.radial.finish_document_load();
        }
        // A minimized/zero-sized window has no presentable viewport. WM_SIZE
        // normally cancels the dissolve, but it may itself have been reentrant.
        if self.scene_transition.is_some() && (unsafe { IsIconic(hwnd) }.as_bool()
            || intersect(layout.viewport, layout.client).is_none())
        {
            self.scene_transition = None;
            self.radial.finish_document_load();
        }
        let scene_frame = self.scene_transition.is_some();
        if scene_frame {
            // Keep requesting the entire viewport until the first dark frame
            // and the final undimmed frame have actually been presented.
            // A partial toast/hover repaint cannot finish a scene dissolve.
            repaint_rect(hwnd, layout.viewport);
        }
        let old = self.radial.footprint(bounds, scale);
        let previous_cards = self.animated_card_bounds(&layout);
        let overlay = self.overlay.tick();
        let organizer_menu = self.tick_organizer_menu(hwnd, &layout);
        let switched_drawer = if self.overlay.drawer_closed() {
            if let Some(sheet) = self.pending_drawer.take() {
                self.open_sheet(hwnd, sheet);
                true
            } else {
                self.drawer_tool = None;
                false
            }
        } else {
            false
        };
        if !self.overlay.popup_open && self.overlay.popup_opacity == 0.0 { self.chrome_visual = None; }
        let radial = !self.radial.showing_during_load() && {
            let obstacles = self.radial_obstacles(&layout);
            self.radial.tick(bounds, layout.scale, &obstacles)
        };
        let zooming = self.zoom_animation.is_some();
        if let Some(zoom) = self.zoom_animation {
            let progress = zoom.started.elapsed().as_secs_f32() / ZOOM_TIME.as_secs_f32();
            if progress >= 1.0 {
                self.view = zoom.target;
                self.zoom_animation = None;
                self.defer_view_refresh(hwnd);
            } else {
                self.view = zoom
                    .from
                    .interpolate(zoom.target, 1.0 - (1.0 - progress).powi(3));
            }
            self.view_moving = true;
            repaint_rect(hwnd, layout.viewport);
        }
        let dragging_page = self.page_drag.as_ref().is_some_and(|drag| {
            drag.released.is_some()
                || self.visible.as_ref().is_some_and(|(key, _)| key.index == self.selected)
        });
        if let Some(drag) = &self.page_drag
            && let Some(start) = drag.released
        {
            if start.elapsed() >= PageDrag::RETURN_TIME {
                self.page_drag = None;
            }
            repaint_rect(hwnd, layout.viewport);
        }
        let turn_frame = self
            .page_animation
            .as_ref()
            .and_then(|animation| animation.started.map(|start| (animation.viewport, start, animation.duration())));
        if let Some((damage, start, duration)) = turn_frame {
            if start.elapsed() >= duration {
                self.page_animation = None;
            }
            repaint_rect(hwnd, damage);
        }
        if radial {
            let (bounds, scale) = self.radial_area(&layout);
            let next = self.radial.footprint(bounds, scale);
            repaint_rect(hwnd, union(old, next));
        }
        if overlay {
            let next_cards = self.animated_card_bounds(&layout);
            for &(rect, opacity) in &previous_cards {
                if !next_cards.contains(&(rect, opacity)) {
                    repaint_rect(hwnd, rect);
                }
            }
            for &(rect, opacity) in &next_cards {
                if !previous_cards.contains(&(rect, opacity)) {
                    repaint_rect(hwnd, rect);
                }
            }
        }
        if !radial && !overlay && !organizer_menu && !switched_drawer && !zooming && !self.view_moving && !dragging_page && turn_frame.is_none()
            && !scene_frame && !self.ink.is_drawing() {
            if let Some(clock) = &self.animation {
                clock.stop();
            }
            self.radial.reset_frame_time();
            self.overlay.reset_frame_time();
            let _ = unsafe { KillTimer(Some(hwnd), RADIAL_TIMER) };
            true
        } else {
            false
        }
    }

    fn transform_view(&mut self, hwnd: HWND, from: (f32, f32), to: (f32, f32), factor: f32) {
        self.interrupt_zoom(hwnd);
        let viewport = Layout::new(hwnd, self.fullscreen.is_some()).viewport;
        if let Some(frame) = self.editable_frame() {
            let previous = self.view;
            self.view
                .transform(fit(frame, viewport), viewport, from, to, factor);
            if self.view != previous {
                self.page_animation = None;
                self.view_moving = true;
                self.view_panning = self.view.zoom() == previous.zoom();
                self.defer_view_refresh(hwnd);
                repaint_rect(hwnd, viewport);
                self.animate(hwnd);
            }
        }
    }

    fn defer_view_refresh(&self, hwnd: HWND) {
        unsafe { SetTimer(Some(hwnd), RESIZE_TIMER, VIEW_SETTLE_MS, None) };
    }

    fn interrupt_zoom(&mut self, hwnd: HWND) {
        if self.zoom_animation.take().is_some() && self.view_moving {
            self.defer_view_refresh(hwnd);
        }
    }

    fn reset_view(&mut self, hwnd: HWND) {
        self.zoom_animation = None;
        self.view_moving = false;
        self.page_animation = None;
        self.view = View::default();
        self.refresh(hwnd);
    }

    fn zoom_step(&mut self, hwnd: HWND, step: i32) {
        let Some(frame) = self.editable_frame() else {
            return;
        };
        if self.ink.is_drawing() {
            return;
        }
        let level = self
            .zoom_animation
            .map_or(self.view.zoom(), |zoom| zoom.target.zoom());
        let next = (level * 1.25_f32.powi(step)).clamp(1.0, 4.0);
        if next == level {
            return;
        }
        let viewport = Layout::new(hwnd, self.fullscreen.is_some()).viewport;
        let center = viewport_center(viewport);
        let mut target = self.view;
        target.transform(
            fit(frame, viewport),
            viewport,
            center,
            center,
            next / self.view.zoom(),
        );
        self.page_animation = None;
        self.view_panning = false;
        self.zoom_animation = Some(ZoomAnimation {
            from: self.view,
            target,
            started: Instant::now(),
        });
        self.animate(hwnd);
    }

    fn mouse_down(&mut self, hwnd: HWND, point: POINT) {
        if (self.organizer_open() && self.browse_contact(hwnd,WM_POINTERDOWN,MOUSE,point))
            || self.chrome_contact(hwnd, WM_POINTERDOWN, MOUSE, point)
            || self.overlay_input(hwnd, WM_POINTERDOWN, MOUSE, point)
            || self.browse_contact(hwnd, WM_POINTERDOWN, MOUSE, point)
            || self.radial_input(hwnd, WM_POINTERDOWN, MOUSE, point)
        {
            unsafe {
                SetCapture(hwnd);
            }
            return;
        }
        if self.page_animation.take().is_some() {
            repaint(hwnd);
        }
        self.interrupt_zoom(hwnd);
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if self.settings.tap_turn
            && self.view.zoom() == 1.0
            && (point.x < layout.client.right / 5 || point.x > layout.client.right * 4 / 5)
        {
            return;
        }
        let settings = self.settings;
        if inside(layout.viewport, point)
            && let Some(area) = self.page_area(hwnd)
            && self.ink.begin(
                MOUSE,
                layout.ink_area(area),
                point,
                0.5,
                self.tool,
                &settings,
            )
        {
            unsafe {
                SetCapture(hwnd);
            }
            self.repaint_ink(hwnd, area);
        }
    }

    fn pointer_message(&mut self, hwnd: HWND, msg: u32, id: u32) -> bool {
        let mut pointer_type = PT_POINTER;
        if unsafe { GetPointerType(id, &mut pointer_type) }.is_err() {
            return false;
        }
        if self.organizer_open() && matches!(pointer_type,PT_PEN|PT_TOUCH) && let Some(point)=pointer_position(hwnd,id){return self.browse_contact(hwnd,msg,id,point);}
        if pointer_type == PT_TOUCHPAD {
            return self.trackpad_message(hwnd, msg, id);
        }
        if pointer_type == PT_PEN
            && matches!(msg, WM_POINTERENTER | WM_POINTERUPDATE)
            && !self.ink.is_drawing()
        {
            self.reveal_utilities(hwnd);
        }
        if msg == WM_POINTERENTER {
            return false;
        }
        if (pointer_type == PT_PEN || pointer_type == PT_TOUCH)
            && !self.ink.is_drawing()
            && (msg == WM_POINTERDOWN
                || self.radial.grabbed(id)
                || self.document_contact_active(id)
                || self.chrome_press.is_some_and(|(contact, _)| contact == id)
                || self.overlay.grab.is_some_and(|grab| grab.id == id))
        {
            let mut info = POINTER_INFO::default();
            if unsafe { GetPointerInfo(id, &mut info) }.is_ok() {
                let mut point = info.ptPixelLocation;
                let _ = unsafe { ScreenToClient(hwnd, &mut point) };
                if (self.radial.grabbed(id) && self.radial_input(hwnd, msg, id, point))
                    || self.chrome_contact(hwnd, msg, id, point)
                    || self.overlay_input(hwnd, msg, id, point)
                    || (!self.page_grid_open() && self.radial_input(hwnd, msg, id, point))
                {
                    return true;
                }
            }
        }
        if matches!(pointer_type, PT_PEN | PT_TOUCH)
            && (self.total == 0 || self.page_grid_open())
            && let Some(point) = pointer_position(hwnd, id)
            && self.browse_contact(hwnd, msg, id, point)
        {
            return true;
        }
        match pointer_type {
            PT_PEN => {
                if self.current_score().is_some_and(|score| score.source.is_none()) { return true; }
                if msg == WM_POINTERDOWN {
                    self.interrupt_zoom(hwnd);
                }
                let Some(frame) = self.editable_frame() else {
                    return false;
                };
                let layout = Layout::new(hwnd, self.fullscreen.is_some());
                let area = self
                    .view
                    .bounds(fit(frame, layout.viewport), layout.viewport);
                if msg == WM_POINTERDOWN {
                    let mut info = POINTER_INFO::default();
                    if unsafe { GetPointerInfo(id, &mut info) }.is_ok() {
                        let mut point = info.ptPixelLocation;
                        let _ = unsafe { ScreenToClient(hwnd, &mut point) };
                        if !inside(layout.viewport, point) {
                            return false;
                        }
                    }
                    if self.page_animation.take().is_some() {
                        repaint(hwnd);
                    }
                }
                if self.ink.pen(
                    hwnd,
                    layout.ink_area(area),
                    msg,
                    id,
                    self.tool,
                    &self.settings,
                ) {
                    self.touch = Touch::default();
                    if msg == WM_POINTERUP {
                        self.complete_ink_contact(hwnd);
                    } else if !self.ink.is_drawing() {
                        self.schedule_ink_save(hwnd);
                    }
                    self.repaint_ink(hwnd, area);
                    return true;
                }
                false
            }
            PT_TOUCH => {
                if msg == WM_POINTERDOWN {
                    // Reveal after hit testing, so a tap on an empty score area cannot activate
                    // a control that was hidden when the user touched the screen.
                    self.reveal_utilities(hwnd);
                }
                self.touch_message(hwnd, msg, id)
            }
            _ => false,
        }
    }

    fn trackpad_message(&mut self, hwnd: HWND, msg: u32, id: u32) -> bool {
        if !matches!(msg, WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP) {
            return false;
        }
        let available = self.total > 0
            && !self.ink.is_drawing()
            && !self.overlay.drawer
            && self.overlay.grab.is_none()
            && self.chrome_menu.is_none();
        let zoomed = self.view.zoom() > 1.0;
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let Some(movement) = self.trackpad.as_mut().and_then(|trackpad| {
            trackpad.input(id, msg == WM_POINTERDOWN, available, zoomed, layout.dpi)
        }) else {
            return false;
        };
        if available {
            self.reveal_utilities(hwnd);
            if movement.pages != 0 {
                self.turn_by_gesture(hwnd, movement.pages);
            }
            if movement.pan != 0.0 || movement.zoom != 1.0 {
                let mut anchor = movement.anchor;
                let _ = unsafe { ScreenToClient(hwnd, &mut anchor) };
                let from = (anchor.x as f32, anchor.y as f32);
                self.transform_view(hwnd, from, (from.0, from.1 + movement.pan), movement.zoom);
            }
        }
        true
    }

    fn radial_input(&mut self, hwnd: HWND, msg: u32, id: u32, point: POINT) -> bool {
        if self.visible.is_none() && self.fullscreen.is_none() {
            return false;
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let (bounds, scale) = self.radial_area(&layout);
        let old = self.radial.footprint(bounds, scale);
        match msg {
            WM_POINTERDOWN if !self.ink.is_drawing() => {
                return self.radial.begin(bounds, scale, id, point);
            }
            WM_POINTERUPDATE if self.radial.grabbed(id) => {
                self.radial.move_to(scale, id, point);
                self.animate(hwnd);
                return true;
            }
            WM_POINTERUP if self.radial.grabbed(id) => {
                let command = self.radial.finish(bounds, scale, id, point);
                if let Some(command) = command {
                    self.command(hwnd, command);
                }
                self.animate(hwnd);
            }
            _ => return false,
        }
        repaint_rect(hwnd, union(old, self.radial.footprint(bounds, scale)));
        true
    }

    fn touch_message(&mut self, hwnd: HWND, msg: u32, id: u32) -> bool {
        if self.ink.is_drawing() && !self.ink.has_contact(id) {
            return true;
        }
        let Some(point) = pointer_position(hwnd, id) else {
            return false;
        };
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if self.ink.has_contact(id) {
            if let Some(area) = self.page_area(hwnd) {
                self.ink.contact_update(id, area, point);
                self.repaint_ink(hwnd, area);
            }
            if msg == WM_POINTERUP {
                self.complete_ink_contact(hwnd);
            }
            return true;
        }
        if msg == WM_POINTERDOWN {
            if self.page_drag.take().is_some() || self.page_animation.take().is_some() {
                repaint(hwnd);
            }
            self.interrupt_zoom(hwnd);
            if self.tool == Tool::Select
                && inside(layout.viewport, point)
                && let Some(area) = self.page_area(hwnd)
                && self.ink.selected_hit(layout.ink_area(area), point)
                && self.ink.begin(
                    id,
                    layout.ink_area(area),
                    point,
                    0.5,
                    self.tool,
                    &self.settings,
                )
            {
                self.repaint_ink(hwnd, area);
                return true;
            }
            self.touch.down(id, point);
            return true;
        }
        let motion = if msg == WM_POINTERUPDATE {
            self.touch_move(hwnd, id, point, layout.scale)
        } else {
            self.touch.up(id, point, layout.scale)
        };
        match motion {
            Some(Motion::Transform(from, to, factor)) => {
                if self.page_drag.take().is_some() { repaint(hwnd); }
                self.transform_view(hwnd, from, to, factor);
            }
            Some(Motion::Slide(dx)) => self.slide_with_touch(hwnd, &layout, dx),
            Some(Motion::Turn(step)) => {
                let selected = self.selected;
                self.turn_by_gesture(hwnd, step);
                if self.selected == selected {
                    self.release_page_drag(hwnd);
                }
            }
            Some(Motion::Tap) => {
                if matches!(self.tool, Tool::Staff | Tool::Rectangle)
                    && let Some(area) = self.page_area(hwnd)
                    && self.ink.begin(
                        id,
                        layout.ink_area(area),
                        point,
                        0.5,
                        self.tool,
                        &self.settings,
                    )
                {
                    self.complete_ink_contact(hwnd);
                    self.repaint_ink(hwnd, area);
                    return true;
                }
                if inside(layout.viewport, point)
                    && let Some(area) = self.page_area(hwnd)
                    && self.ink.select_shape(area, point)
                {
                    self.enter_selection(hwnd);
                    repaint(hwnd);
                } else {
                    self.click(hwnd, point);
                    repaint(hwnd);
                }
            }
            None if msg == WM_POINTERUP => self.release_page_drag(hwnd),
            None => {}
        }
        true
    }

    fn slide_with_touch(&mut self, hwnd: HWND, layout: &Layout, dx: i32) {
        if self.editable_frame().is_none() { return; }
        let width = (layout.viewport.right - layout.viewport.left).max(1);
        let neighbor = if dx < 0 {
            (self.selected + 1 < self.total).then_some(self.selected + 1)
        } else {
            self.selected.checked_sub(1)
        };
        let dx = if neighbor.is_some() {
            dx.clamp(-width, width)
        } else {
            (dx / 4).clamp(-width / 8, width / 8)
        };
        let prepared = neighbor.is_some_and(|index| self.prepared_neighbors.keys().any(|key| key.index == index));
        let drag = self.page_drag.get_or_insert_with(PageDrag::default);
        if drag.neighbor != neighbor {
            drag.neighbor = neighbor;
            drag.ink = Ink::default();
            drag.preview = None;
            if !prepared && let Some(index) = neighbor
                && let Some(store) = &self.store
                && let Some(saver) = &self.saver
                && let Some(score) = self.scores.iter().rev().find(|score| score.first_page <= index)
            {
                let _ = drag.ink.bind_with_import(score.source.as_ref().map(|source| store.page_path(source, score.pdf_page(index))), saver,
                    self.annotation_marks.get(&index).map_or(&[], |m| m.as_slice()));
                drag.ink.set_hidden(self.annotations_hidden);
            }
        }
        drag.dx = dx;
        drag.released = None;
        repaint_rect(hwnd, layout.viewport);
        self.animate(hwnd);
    }

    fn release_page_drag(&mut self, hwnd: HWND) {
        if let Some(drag) = &mut self.page_drag && drag.released.is_none() {
            drag.released = Some(Instant::now());
            self.animate(hwnd);
            repaint(hwnd);
        }
    }

    fn draw_page_drag(&self, dc: HDC, layout: &Layout, clip: RECT, frame: &Frame, drag: &PageDrag) {
        let dx = drag.offset();
        let current = offset(fit(frame, layout.viewport), dx, 0);
        if let Some(page) = &self.page_surface {
            let source = page.composite.as_ref().unwrap_or(&page.raster);
            PageAnimation::copy_shifted(dc, source, page.clip, clip, dx);
            if page.ink_version.is_none() {
                self.ink.draw_committed(dc, current, clip, 0);
            }
        } else {
            with_clip(dc, clip, || draw_bitmap(dc, current, frame));
            self.ink.draw_committed(dc, current, clip, 0);
        }
        if let Some((surface, bounds)) = self.drag_neighbor_surface(drag) && dx != 0 {
            let width = layout.viewport.right - layout.viewport.left;
            PageAnimation::copy_shifted(
                dc, surface, bounds, clip, dx - dx.signum() * width,
            );
        }
    }

    fn drag_neighbor_surface<'a>(&'a self, drag: &'a PageDrag) -> Option<(&'a Surface, RECT)> {
        if let Some(index) = drag.neighbor
            && let Some((_, prepared)) = self.prepared_neighbors.iter().find(|(key, _)| key.index == index)
        {
            let page = &prepared.surface;
            return Some((page.composite.as_ref().unwrap_or(&page.raster), page.clip));
        }
        drag.preview.as_ref().map(|preview| (&preview.surface, preview.bounds))
    }

    fn touch_move(&mut self, hwnd: HWND, id: u32, point: POINT, scale: f32) -> Option<Motion> {
        if self.touch.has_pair() {
            let mut frame = [POINTER_INFO::default(); 16];
            let mut count = frame.len() as u32;
            if unsafe { GetPointerFrameInfo(id, &mut count, Some(frame.as_mut_ptr())) }.is_ok()
                && let Some(motion) = self.touch.moved_pair(
                    frame[..count as usize]
                        .iter()
                        .filter(|info| info.pointerFlags.contains(POINTER_FLAG_INCONTACT))
                        .map(|info| {
                            let mut at = info.ptPixelLocation;
                            let _ = unsafe { ScreenToClient(hwnd, &mut at) };
                            (info.pointerId, at)
                        }),
                )
            {
                return Some(motion);
            }
        }
        self.touch.moved(id, point, self.view.zoom() > 1.0, scale)
    }

    fn click(&mut self, hwnd: HWND, point: POINT) {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if self.settings.tap_turn && self.total > 0 && !self.page_grid_open()
            && self.view.zoom() == 1.0
            && inside(layout.viewport, point)
        {
            let width = layout.client.right;
            if point.x < width / 5 {
                self.turn(hwnd, -1);
            } else if point.x > width * 4 / 5 {
                self.turn(hwnd, 1);
            }
        }
    }

    fn performing(&self) -> bool {
        self.concert && self.fullscreen.is_some()
    }

    fn toggle_fullscreen(&mut self, hwnd: HWND) {
        if self.fullscreen.is_none() && self.total == 0 { return; }
        self.chrome_menu = None;
        self.chrome_hover = None;
        self.chrome_press = None;
        unsafe {
            if let Some(placement) = self.fullscreen.take() {
                if !self.concert || self.total == 0 {
                    SetThreadExecutionState(ES_CONTINUOUS);
                }
                SetWindowLongPtrW(
                    hwnd,
                    GWL_STYLE,
                    (chrome::READER_WINDOW_STYLE | WS_VISIBLE).0 as isize,
                );
                let _ = SetWindowPlacement(hwnd, &placement);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
                );
            } else {
                let mut placement = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                let mut monitor = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let display = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if GetWindowPlacement(hwnd, &mut placement).is_err()
                    || !GetMonitorInfoW(display, &mut monitor).as_bool()
                {
                    return;
                }
                self.fullscreen = Some(placement);
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED);
                SetWindowLongPtrW(
                    hwnd,
                    GWL_STYLE,
                    (WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN).0 as isize,
                );
                let bounds = monitor.rcMonitor;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_FRAMECHANGED | SWP_NOZORDER,
                );
            }
        }
        self.refresh(hwnd);
        self.reveal_utilities(hwnd);
        repaint(hwnd);
    }

    fn show_error(&self, hwnd: HWND, text: &str) {
        if self.startup_pending {
            self.startup_notice.replace(Some(text.to_owned()));
            return;
        }
        let text = HSTRING::from(text);
        unsafe { MessageBoxW(Some(hwnd), &text, w!("ScoreDraw"), MB_OK | MB_ICONWARNING) };
    }

    fn paint(&mut self, hwnd: HWND) {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if let Some(menu) = self.chrome_menu {
            self.chrome_visual = Some(menu);
        }
        let popup_open = self.chrome_menu.is_some();
        if popup_open != self.overlay.popup_open {
            self.overlay.popup_open = popup_open;
            self.animate(hwnd);
        }
        self.sync_search(hwnd, &layout);
        let paint_started = self.turn_probe.as_ref().map(|_| Instant::now());
        let mut paint = PAINTSTRUCT::default();
        let mut presented = false;
        // Test the opacity before drawing: if it reaches zero during painting,
        // this is not yet a guaranteed completely undimmed viewport frame.
        let undimmed_scene = self.scene_transition.is_some_and(|scene| {
            scene.started.is_some() && scene.opacity() == 0
        });
        // PAINTSTRUCT.rcPaint is just the bounding box of the update region:
        // two disjoint hover/toast invalidations may span the viewport without
        // actually covering it. Check the real region only at scene boundaries.
        let full_scene_damage = self.scene_transition.is_some_and(|scene| scene.started.is_none() || undimmed_scene)
            && scene_update_covers_viewport(hwnd, layout.viewport);
        unsafe {
            let dc = BeginPaint(hwnd, &mut paint);
            if !dc.is_invalid() {
                if !self.page_grid_open() && intersect(layout.viewport, paint.rcPaint).is_some() {
                    self.prepare_page_surface(dc, &layout);
                }
                if let Some(drag) = &mut self.page_drag
                    && let Some(index) = drag.neighbor
                    && !self.prepared_neighbors.keys().any(|key| key.index == index)
                    && let Some((_, frame)) = self.cache.iter().find(|(key, _)| key.index == index)
                {
                    drag.prepare(dc, layout.viewport, frame);
                }
                if self.page_animation.is_some() && self.page_surface.is_none() {
                    self.page_animation = None;
                }
                if self.paint_direct2d(hwnd, dc, &layout, paint.rcPaint) {
                    let ended = EndPaint(hwnd, &paint).as_bool();
                    self.record_turn_paint(paint_started, true);
                    if ended {
                        self.start_presented_animations(hwnd, &layout, paint.rcPaint, full_scene_damage, undimmed_scene);
                    }
                    return;
                }
                let (width, height) = (layout.client.right, layout.client.bottom);
                if self
                    .paint_buffer
                    .as_ref()
                    .is_none_or(|surface| !surface.fits(width, height))
                {
                    self.paint_buffer = Surface::new(dc, width, height);
                }
                if let Some(surface) = &self.paint_buffer {
                    let damage = paint.rcPaint;
                    with_clip(surface.dc, damage, || {
                        self.draw(hwnd, surface.dc, &layout, damage)
                    });
                    let area = paint.rcPaint;
                    presented = BitBlt(
                        dc,
                        area.left,
                        area.top,
                        area.right - area.left,
                        area.bottom - area.top,
                        Some(surface.dc),
                        area.left,
                        area.top,
                        SRCCOPY,
                    ).is_ok();
                } else {
                    self.draw(hwnd, dc, &layout, paint.rcPaint);
                    presented = true;
                }
            }
            presented &= EndPaint(hwnd, &paint).as_bool();
        }
        self.record_turn_paint(paint_started, false);
        if presented {
            self.start_presented_animations(hwnd, &layout, paint.rcPaint, full_scene_damage, undimmed_scene);
        }
    }

    fn record_turn_paint(&mut self, started: Option<Instant>, direct2d: bool) {
        if let Some(probe) = &mut self.turn_probe
            && let Some(started) = started
            && let Some((key, frame)) = &self.visible
        {
            probe.painted(key.index, (frame.width, frame.height), started, self.page_animation.is_some(), direct2d);
        }
    }

    fn page_raster_dimension(&self, px: i32) -> u32 {
        let dimension = render_dimension(px);
        if self.turn_probe.as_ref().is_some_and(|probe| probe.smaller) {
            dimension * 3 / 4
        } else {
            dimension
        }
    }

    fn start_presented_animations(&mut self, hwnd: HWND, layout: &Layout, damage: RECT,
        full_scene_damage: bool, undimmed_scene: bool)
    {
        if full_scene_damage && intersect(layout.viewport, damage) == Some(layout.viewport) {
            if let Some(scene) = &mut self.scene_transition && scene.started.is_none() {
                scene.started = Some(Instant::now());
                direct2d::trace(format_args!("Scene transition presented"));
                self.animate(hwnd);
            } else if undimmed_scene && let Some(scene) = self.scene_transition {
                self.scene_transition = None;
                self.radial.finish_document_load();
                if let Some(started) = scene.started {
                    direct2d::trace(format_args!("Scene transition completed in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0));
                }
                // Home search is hidden during the dissolve. Show it now that
                // the undimmed background is visible, without waiting for input.
                if self.visible.is_none() {
                    self.sync_search(hwnd, layout);
                }
            }
        }
        if let Some(animation) = &mut self.page_animation
            && animation.started.is_none()
            && intersect(animation.viewport, damage).is_some()
        {
            animation.started = Some(Instant::now());
            self.animate(hwnd);
        }
    }

    fn prepare_page_surface(&mut self, target: HDC, layout: &Layout) {
        let Some((key, frame)) = &self.visible else {
            self.page_surface = None;
            self.parked_motion_surface = None;
            return;
        };
        if self.parked_motion_surface.as_ref().is_some_and(|page| !Arc::ptr_eq(&page.frame, frame)) {
            self.parked_motion_surface = None;
        }
        let base = fit(frame, layout.viewport);
        let awaiting_detail = self.desired.is_some_and(|desired| {
            key.index == desired.index && *key != desired && self.queued.contains(&desired)
        });
        let view_bounds = self.view.bounds(base, layout.viewport);
        let moving = self.view_moving || (awaiting_detail && self.view.zoom() > 1.0);
        let (bounds, clip) = if moving {
            // Keep all source pixels and newly exposed edges available during the gesture.
            let full_page = RECT {
                right: frame.width,
                bottom: frame.height,
                ..Default::default()
            };
            (full_page, full_page)
        } else {
            let bounds = view_bounds;
            let Some(clip) = intersect(bounds, layout.viewport) else {
                self.page_surface = None;
                return;
            };
            (bounds, clip)
        };
        let changed = self.page_surface.as_ref().is_none_or(|page| {
            !Arc::ptr_eq(&page.frame, frame) || page.bounds != bounds || page.clip != clip
        });
        if changed {
            let mut reuse = self.page_surface.take();
            // A second pan at the same detail level can use the full-page pixels
            // and existing ink immediately. A different PDF render must never
            // reuse that composite, even when its dimensions match.
            if moving {
                self.page_surface = self.parked_motion_surface.take();
            } else if let Some(page) = reuse.as_ref()
                && Arc::ptr_eq(&page.frame, frame)
                && page.is_full_frame()
                && page.can_park_for_next_gesture()
            {
                self.parked_motion_surface = reuse.take();
            }
            if self.page_surface.is_none() {
                self.page_surface = PageSurface::new(target, frame.clone(), bounds, clip, reuse);
            }
        }
        if let Some(page) = &mut self.page_surface {
            page.update_marks(target, &self.ink);
            if self.direct2d.is_none() && self.view_moving && self.view_panning {
                page.prepare_pan(target, view_bounds);
            }
        }
    }

    fn draw(&self, hwnd: HWND, dc: HDC, layout: &Layout, damage: RECT) {
        fill(dc, damage, BACKGROUND);
        if self.page_grid_open() {
            self.draw_page_grid(dc, layout, damage);
        } else if let Some((_, frame)) = &self.visible {
            let bounds = self
                .view
                .bounds(fit(frame, layout.viewport), layout.viewport);
            if let Some(clip) = intersect(layout.viewport, damage) {
                if let Some(drag) = &self.page_drag {
                    self.draw_page_drag(dc, layout, clip, frame, drag);
                } else if !self.page_animation.as_ref().is_some_and(|animation| {
                    animation.draw(dc, clip, self.page_surface.as_ref())
                })
                {
                    if let Some(page) = &self.page_surface {
                        page.draw(dc, bounds, clip);
                    } else {
                        with_clip(dc, clip, || draw_bitmap(dc, bounds, frame));
                    }
                    if self.page_surface.as_ref().is_none_or(|page| page.ink_version.is_none()) {
                        self.ink.draw_committed(dc, bounds, clip, 0);
                    }
                    self.ink
                        .draw_live(dc, layout.ink_area(bounds), clip, self.tool);
                }
            }
        } else if !self.status.is_empty() {
            text(dc, layout.viewport, &self.status, MUTED, layout.px(17));
        } else {
            self.draw_home(dc, layout, damage);
        }
        self.draw_scene_transition(dc, layout, damage);
        self.draw_chrome(hwnd, dc, layout, damage);
    }

    fn draw_chrome(&self, hwnd: HWND, dc: HDC, layout: &Layout, damage: RECT) {
        if let Some(strip) = layout.strip
            && intersect(strip.rect, damage).is_some()
        {
            let caption = if !self.status.is_empty() {
                self.status.as_str()
            } else {
                self.current_score()
                    .map_or("ScoreDraw", |score| score.title.as_str())
            };
            strip.draw(
                dc,
                if !self.workspace.tabs.is_empty() { "" } else { caption },
                self.chrome_hover,
                self.chrome_menu,
                unsafe { IsZoomed(hwnd) }.as_bool(),
                self.organizer_open(),
            );
            self.draw_documents(dc, strip);
        }
        let save = self.save_status();
        if !self.page_grid_open() {
            self.draw_radial(dc, layout, damage, &save);
        }
        let notice = match &save {
            SaveStatus::Failed(_) => tr!("Salvataggio sospeso", "Saving paused"),
            SaveStatus::Recovered(paths) if paths.len() > 1 => {
                tr!("Copie di recupero", "Recovery copies")
            }
            SaveStatus::Recovered(_) => tr!("Copia di recupero", "Recovery copy"),
            SaveStatus::Saving if self.fullscreen.is_none() => tr!("Salvataggio…", "Saving…"),
            _ if self.recovered_page => tr!("Annotazioni recuperate", "Recovered annotations"),
            _ => "",
        };
        let bounds = layout.save_notice();
        if !notice.is_empty() && intersect(bounds, damage).is_some() {
            button(dc, bounds, notice, false, layout.scale);
        }
        self.draw_overlays(dc, layout, damage);
        self.draw_document_drag(dc, layout);
    }

    fn radial_area(&self, layout: &Layout) -> (RECT, f32) {
        let area = layout.viewport;
        (area, self.radial.display_scale(area, layout.scale))
    }

    fn chrome_cards_for(&self, layout: &Layout, menu: Option<chrome::Menu>) -> impl Iterator<Item = overlay::Card> {
        (menu == Some(chrome::Menu::Annotations))
            .then(|| self.chrome_card_for(layout, chrome::Menu::Edit)).flatten().into_iter()
            .chain(menu.and_then(|m| self.chrome_card_for(layout, m)))
    }

    fn animated_card_bounds(&self, layout: &Layout) -> Vec<(RECT, f32)> {
        let closing_popup = self.chrome_menu.is_none().then_some(self.chrome_visual).flatten();
        self.cards(layout).into_iter().chain(self.chrome_cards_for(layout, closing_popup))
            .map(|card| (card.rect, card.opacity))
            .collect()
    }

    fn reader_chrome_visible(&self) -> bool {
        self.visible.is_some() || self.radial.showing_during_load()
    }

    fn radial_obstacles(&self, layout: &Layout) -> Vec<RECT> {
        if !self.reader_chrome_visible() || self.page_grid_open() {
            return Vec::new();
        }
        let closing_popup = self.chrome_menu.is_none().then_some(self.chrome_visual).flatten();
        self.cards(layout).into_iter().chain(self.chrome_cards_for(layout, closing_popup))
            .filter(|card| !card.drawer)
            .filter_map(|card| intersect(card.rect, layout.viewport))
            .collect()
    }

    fn hover_radial(&self, hwnd: HWND, point: Option<POINT>) {
        if self.overlay_hover == point || !self.reader_chrome_visible() || self.page_grid_open() { return; }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let (bounds, scale) = self.radial_area(&layout);
        let hit = |p| self.radial.hover(bounds, scale, p);
        let old = self.overlay_hover.and_then(hit);
        let new = point.and_then(hit);
        if old != new {
            for (_, rect) in old.into_iter().chain(new) {
                repaint_rect(hwnd, crate::radial::paint_bounds(rect, scale));
            }
        }
    }

    fn draw_radial(&self, dc: HDC, layout: &Layout, damage: RECT, save: &SaveStatus) {
        let (radial_bounds, scale) = self.radial_area(&layout);
        if self.reader_chrome_visible()
            && intersect(self.radial.footprint(radial_bounds, scale), damage).is_some()
        {
            let Some(canvas) = Canvas::new(dc) else { return };
            canvas.clip(radial_bounds);
            let disc = |rect, fill, border, width| {
                draw_radial_disc(&canvas, rect, fill, border, width);
            };
            let shadowed_disc = |rect, fill, border, width| {
                let outer = crate::radial::shadow_rect(rect, scale, crate::radial::SHADOW_SPREAD);
                let ratio = (rect.right - rect.left) as f32 / (outer.right - outer.left).max(1) as f32;
                if !canvas.soft_shadow(outer, ratio) {
                    for (spread, alpha) in crate::radial::SHADOW_LAYERS {
                        canvas.ellipse(crate::radial::shadow_rect(rect, scale, spread),
                            canvas::argb(COLORREF(0), alpha), 0, 0.0);
                    }
                }
                disc(rect, fill, border, width);
            };
            let hot = self.overlay_hover.and_then(|p| self.radial.hover(radial_bounds, scale, p)).map(|(target, _)| target);
            let mut labels = Vec::with_capacity(12);
            let hub = self.radial.hub(radial_bounds, scale);
            // B1: paint only the decorative dots, behind all discs and shadows.
            let tint = blend_color(ACCENT, BACKGROUND, 24);
            for (dots, alpha) in self.radial.connectors(radial_bounds, scale) {
                canvas.opaque_stroke::<3>(std::iter::empty(), dots.into_iter(), canvas::argb(tint, alpha));
            }
            for (command, rect) in self.radial.items(radial_bounds, scale) {
                let selected = command == Command::Tool(self.tool);
                let tone = radial_tint(command);
                shadowed_disc(
                    rect,
                    blend_color(PANEL, tone, match (selected, hot == Some(crate::radial::Target::Item(command))) {
                        (true, true) => 40, (true, false) => 28, (false, true) => 23, (false, false) => 9,
                    }),
                    tone,
                    scale * 2.4,
                );
                let radius = (rect.bottom - rect.top) as f32 / 2.0;
                let center = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
                let icon_box = RECT {
                    top: center.1 - (radius * 0.66).round() as i32,
                    bottom: center.1 + 1,
                    ..rect
                };
                let label_bottom = (radius * 0.49).floor() as i32;
                // Fit the entire text box inside the chord at its lowest point.
                let inset = (radius.powi(2) - (label_bottom as f32).powi(2)).sqrt() as i32 - 2;
                let label_box = RECT {
                    left: center.0 - inset,
                    right: center.0 + inset,
                    top: icon_box.bottom,
                    bottom: center.1 + label_bottom,
                };
                icons::draw_on(&canvas, command.icon(), icon_box, radius * 0.72, tone);
                labels.push((label_box, command.label(), (radius * 0.36).round() as i32));
            }
            for (command, rect) in self.radial.options(radial_bounds, scale) {
                let fill = if hot == Some(crate::radial::Target::Item(command)) { blend_color(SURFACE, ACCENT, 25) } else { SURFACE };
                shadowed_disc(rect, fill, ACCENT, 1.7 * scale);
                labels.push((rect, "⋯", (15.0 * scale).round() as i32));
            }
            let glyph = if self.sound.running(0) {
                Glyph::Music
            } else {
                Command::Tool(self.tool).icon()
            };
            shadowed_disc(
                hub,
                if hot == Some(crate::radial::Target::Hub) { blend_color(ACCENT, TEXT, 25) } else { ACCENT },
                if matches!(save, SaveStatus::Failed(_) | SaveStatus::Recovered(_)) {
                    ALERT
                } else {
                    blend_color(ACCENT, BACKGROUND, 24)
                },
                scale * 2.2,
            );
            let (closed_pose, open_pose) = self.radial.hub_icon_poses();
            icons::draw_on_transformed(&canvas, glyph, hub, 25.0 * scale, BACKGROUND,
                closed_pose.angle, closed_pose.alpha);
            icons::draw_on_transformed(&canvas, Glyph::X, hub, 25.0 * scale, BACKGROUND,
                open_pose.angle, open_pose.alpha);
            if closed_pose.alpha > 0 && !self.sound.running(0) {
                let settings = self.settings;
                let accent = match self.tool {
                    Tool::Pen => Some(settings.pen.color),
                    Tool::Highlighter => Some(settings.highlighter.color),
                    Tool::Staff => Some(settings.staff.color),
                    Tool::Rectangle => Some(settings.rectangle.color),
                    _ => None,
                };
                if let Some(accent) = accent {
                    let dot = (11.0 * scale).round() as i32;
                    let rect = RECT {
                        left: hub.right - dot * 2,
                        top: hub.bottom - dot * 2,
                        right: hub.right - dot,
                        bottom: hub.bottom - dot,
                    };
                    canvas.ellipse(rect, canvas::argb(COLORREF(accent), closed_pose.alpha),
                        canvas::argb(PANEL, closed_pose.alpha), scale);
                }
            }
            drop(canvas);
            with_clip(dc, radial_bounds, || {
                for (bounds, label, size) in labels {
                    draw_text(dc, bounds, label, TEXT, size, true, DT_CENTER);
                }
            });
        }
    }
}

#[derive(Clone, Copy)]
struct ZoomAnimation {
    from: View,
    target: View,
    started: Instant,
}

struct PageSurface {
    frame: Arc<Frame>,
    bounds: RECT,
    clip: RECT,
    raster: Surface,
    composite: Option<Surface>,
    ink_version: Option<LayerVersion>,
    pan_raster: Option<Surface>,
}

struct PreparedPage {
    surface: PageSurface,
    ink: Ink,
    recovered: bool,
}

#[derive(Default)]
struct PageDrag {
    dx: i32,
    neighbor: Option<u32>,
    ink: Ink,
    preview: Option<DragPreview>,
    released: Option<Instant>,
}

struct DragPreview {
    frame: Arc<Frame>,
    bounds: RECT,
    surface: Surface,
}

impl PageDrag {
    const RETURN_TIME: Duration = Duration::from_millis(135);

    fn prepare(&mut self, target: HDC, viewport: RECT, frame: &Arc<Frame>) {
        let bounds = fit(frame, viewport);
        if self.preview.as_ref().is_some_and(|cached| {
            Arc::ptr_eq(&cached.frame, frame) && cached.bounds == bounds
        }) {
            return;
        }
        let rect = offset(bounds, -bounds.left, -bounds.top);
        let Some(surface) = Surface::new(target, rect.right, rect.bottom) else { return };
        draw_bitmap(surface.dc, rect, frame);
        self.ink.draw_committed(surface.dc, rect, rect, 0);
        self.preview = Some(DragPreview { frame: frame.clone(), bounds, surface });
    }

    fn offset(&self) -> i32 {
        let remaining = self.released.map_or(1.0, |start| {
            1.0 - (start.elapsed().as_secs_f32() / Self::RETURN_TIME.as_secs_f32()).min(1.0)
        });
        (self.dx as f32 * remaining.powi(2)).round() as i32
    }
}

struct PageAnimation {
    outgoing: Surface,
    clip: RECT,
    forward: bool,
    distance: i32,
    rapid: bool,
    viewport: RECT,
    started: Option<Instant>,
}

impl PageAnimation {
    fn duration(&self) -> Duration {
        let width = (self.viewport.right - self.viewport.left).max(1);
        let duration = 235 - 145 * i64::from(self.distance.min(width)) / i64::from(width);
        Duration::from_millis(if self.rapid { duration.min(125) } else { duration } as u64)
    }

    fn draw(&self, dc: HDC, damage: RECT, incoming: Option<&PageSurface>) -> bool {
        let Some((travel, width, direction, edge, progress)) = self.position() else { return false };
        let Some(damage) = intersect(self.viewport, damage) else { return false };
        let Some(incoming) = incoming else { return false };
        Self::copy_shifted(dc, &self.outgoing, self.clip, damage, travel);
        let source = incoming.composite.as_ref().unwrap_or(&incoming.raster);
        Self::copy_shifted(dc, source, incoming.clip, damage, travel - width * direction);
        with_clip(dc, damage, || self.draw_edge(dc, edge, direction, progress));
        true
    }

    fn position(&self) -> Option<(i32, i32, i32, i32, f32)> {
        let progress = self.started.map_or(0.0, |start| start.elapsed().as_secs_f32() / self.duration().as_secs_f32());
        if progress >= 1.0 {
            return None;
        }
        let width = self.viewport.right - self.viewport.left;
        let eased = 1.0 - (1.0 - progress).powi(2);
        let start = self.distance.clamp(0, width);
        let distance = start + ((width - start) as f32 * eased).round() as i32;
        let direction = if self.forward { -1 } else { 1 };
        let edge = if self.forward { self.viewport.right - distance } else { self.viewport.left + distance };
        Some((distance * direction, width, direction, edge, progress))
    }

    fn copy_shifted(dc: HDC, source: &Surface, bounds: RECT, damage: RECT, dx: i32) {
        let shifted = offset(bounds, dx, 0);
        if let Some(rect) = intersect(shifted, damage) {
            source.copy_to(dc, rect, rect.left - shifted.left, rect.top - shifted.top);
        }
    }

    fn draw_edge(&self, dc: HDC, edge: i32, direction: i32, progress: f32) {
        let Some(canvas) = Canvas::new(dc) else { return };
        let top = self.clip.top as f32;
        let height = (self.clip.bottom - self.clip.top) as f32;
        let strength = (progress * 10.0).min((1.0 - progress) * 10.0).min(1.0);
        let side = -direction;
        for stripe in 0..10 {
            let x = edge + if side > 0 { stripe } else { -stripe - 1 };
            let alpha = ((10 - stripe) as f32 * 5.0 * strength) as u8;
            canvas.rectangle(x as f32, top, 1.0, height, canvas::argb(COLORREF(0), alpha));
        }
    }
}

impl PageSurface {
    fn is_full_frame(&self) -> bool {
        self.bounds == self.clip && self.bounds == (RECT {
            right: self.frame.width,
            bottom: self.frame.height,
            ..Default::default()
        })
    }

    fn can_park_for_next_gesture(&self) -> bool {
        const MAX_PARKED_PIXELS: i64 = 12 * 1024 * 1024; // 48 MiB at 32 bits per pixel.
        let size = |surface: &Surface| i64::from(surface.width) * i64::from(surface.height);
        size(&self.raster)
            + self.composite.as_ref().map_or(0, size)
            + self.pan_raster.as_ref().map_or(0, size)
            <= MAX_PARKED_PIXELS
    }

    fn new(target: HDC, frame: Arc<Frame>, bounds: RECT, clip: RECT, reuse: Option<Self>) -> Option<Self> {
        let (w, h) = (clip.right - clip.left, clip.bottom - clip.top);
        let (mut raster, composite) = match reuse.filter(|page| page.raster.fits(w, h)) {
            Some(page) => (page.raster, page.composite),
            // The same CPU bitmap can serve GDI and Direct2D without a GetDIBits
            // readback and extra full-page allocation on its first GPU upload.
            None => (Surface::new_pixels(target, w, h)?, None),
        };
        if bounds == clip
            && raster.fits(frame.width, frame.height)
            && let Some(pixels) = raster.pixels
            && frame.pixels.len() == w as usize * h as usize * 4
            && unsafe { GdiFlush() }.as_bool()
        {
            // PDFium and the mapped DIB are both top-down, tightly packed BGRA.
            // Scaling and clipping still use the normal high-quality GDI path.
            unsafe { std::ptr::copy_nonoverlapping(frame.pixels.as_ptr(), pixels.as_ptr(), frame.pixels.len()) };
        } else {
            draw_bitmap(raster.dc, offset(bounds, -clip.left, -clip.top), &frame);
        }
        raster.revision += 1;
        Some(Self { frame, bounds, clip, raster, composite, ink_version: None, pan_raster: None })
    }

    fn update_marks(&mut self, target: HDC, ink: &Ink) {
        let version = ink.layer_version();
        if self.ink_version == Some(version) {
            return;
        }
        if version.count == 0 {
            self.pan_raster = None;
            self.composite = None;
            self.ink_version = Some(version);
            return;
        }
        let (w, h) = (self.raster.width, self.raster.height);
        if self.composite.is_none() {
            self.composite = Surface::new_pixels(target, w, h);
        }
        if let Some(composite) = &mut self.composite {
            let local = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let first = version
                .append_from(self.ink_version)
                .filter(|first| *first > 0);
            let area = offset(self.bounds, -self.clip.left, -self.clip.top);
            let change = first.map_or_else(
                || ink.edited_damage(area, self.ink_version),
                |start| ink.committed_damage(area, start),
            );
            let damage = if let Some(damage) = change {
                let Some(damage) = intersect(local, damage) else {
                    // The newly committed marks are outside this crop. Advance
                    // the ink bookkeeping, but leave the bitmap and GPU texture alone.
                    self.ink_version = Some(version);
                    return;
                };
                Some(damage)
            } else {
                None
            };
            self.pan_raster = None;
            let redraw = damage.unwrap_or(local);
            if first.is_none() {
                self.raster.copy_to(composite.dc, redraw, redraw.left, redraw.top);
            }
            ink.draw_committed(composite.dc, area, redraw, first.unwrap_or(0));
            composite.patch = damage;
            composite.revision += 1;
            self.ink_version = Some(version);
        }
    }

    fn draw(&self, dc: HDC, bounds: RECT, clip: RECT) {
        let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
        if let Some(pan) = self.pan_raster.as_ref().filter(|surface| surface.fits(width, height)) {
            if let Some(to) = intersect(bounds, clip) {
                pan.copy_to(dc, to, to.left - bounds.left, to.top - bounds.top);
            }
            return;
        }
        let source = self.composite.as_ref().unwrap_or(&self.raster);
        if self.bounds != bounds
            && self.bounds == self.clip
            && source.fits(bounds.right - bounds.left, bounds.bottom - bounds.top)
        {
            if let Some(to) = intersect(bounds, clip) {
                source.copy_to(dc, to, to.left - bounds.left, to.top - bounds.top);
            }
        } else if self.bounds != bounds {
            with_clip(dc, clip, || source.stretch_to(dc, bounds));
        } else if let Some(to) = intersect(self.clip, clip) {
            source.copy_to(dc, to, to.left - self.clip.left, to.top - self.clip.top);
        }
    }

    fn prepare_pan(&mut self, target: HDC, bounds: RECT) {
        let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
        // Keep one scaled page for panning at a fixed zoom. Bound its memory
        // independently of display size and the maximum zoom.
        if i64::from(width) * i64::from(height) > 8_000_000 {
            self.pan_raster = None;
            return;
        }
        let source = self.composite.as_ref().unwrap_or(&self.raster);
        if source.fits(width, height)
            || self.pan_raster.as_ref().is_some_and(|surface| surface.fits(width, height))
        {
            return;
        }
        self.pan_raster = Surface::new(target, width, height);
        if let Some(pan) = &self.pan_raster {
            source.stretch_to(pan.dc, RECT { right: width, bottom: height, ..Default::default() });
        }
    }
}

// Rasterize a virtual setlist sheet directly to BGRA. No temporary PDF, no
// revision identity, and no document resources or user paths are involved.
pub(crate) fn placeholder_frame(title: &str, note: &str, width: u32, height: u32) -> Option<Frame> {
    let factor = (width as f64 / 210.0).min(height as f64 / 297.0);
    let width = ((210.0 * factor).round() as i32).max(1);
    let height = ((297.0 * factor).round() as i32).max(1);
    let size = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    // The calling render queue already bounds page raster dimensions.
    if size > 96 * 1024 * 1024 { return None; }
    let screen = unsafe { GetDC(None) };
    if screen.is_invalid() { return None; }
    let surface = Surface::new_pixels(screen, width, height);
    unsafe { ReleaseDC(None, screen); }
    let surface = surface?;
    let dc = surface.dc;
    let ink = COLORREF(0x46584b);
    let accent = COLORREF(0x7d9283);
    fill(dc, RECT { right: width, bottom: height, ..Default::default() }, COLORREF(0xf4f8f6));
    let inset = (width / 16).max(2);
    let stroke = (width / 230).max(1);
    let dash = stroke * 5;
    let right = (width - inset).max(inset);
    let bottom = (height - inset).max(inset);
    for x in (inset..right).step_by((dash * 2) as usize) {
        let line = RECT { left: x, right: (x + dash).min(right), top: inset, bottom: inset + stroke };
        fill(dc, line, accent);
        fill(dc, RECT { top: bottom - stroke, bottom, ..line }, accent);
    }
    for y in (inset..bottom).step_by((dash * 2) as usize) {
        let line = RECT { left: inset, right: inset + stroke, top: y, bottom: (y + dash).min(bottom) };
        fill(dc, line, accent);
        fill(dc, RECT { left: right - stroke, right, ..line }, accent);
    }
    let left = (inset * 2).min(width / 3);
    let right = width - left;
    let label_size = (width / 29).max(1);
    text(dc, RECT { left, right, top: height / 5, bottom: height / 3 },
        tr!("SEGNAPOSTO", "PLACEHOLDER"), accent, label_size);
    let title_size = (width / 14).max(1);
    placeholder_text(dc, RECT { left, right, top: height * 34 / 100, bottom: height * 60 / 100 },
        title, ink, title_size);
    if !note.is_empty() {
        placeholder_text(dc, RECT { left, right, top: height * 62 / 100, bottom: height * 82 / 100 },
            note, ink, (width / 24).max(1));
    }
    unsafe { let _ = GdiFlush(); }
    let mut pixels = unsafe { std::slice::from_raw_parts(surface.pixels?.as_ptr(), size) }.to_vec();
    for pixel in pixels.chunks_exact_mut(4) { pixel[3] = 255; }
    Some(Frame { width, height, pixels })
}

fn placeholder_text(dc: HDC, area: RECT, label: &str, color: COLORREF, size: i32) {
    if label.is_empty() { return; }
    let mut utf16: Vec<u16> = label.encode_utf16().take(600).collect();
    unsafe {
        // Use the ordinary system font and a word-wrapped measured rectangle.
        let mut size = size.max(1);
        let previous = SelectObject(dc, text_font(size).into());
        let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
        let mut measured = area;
        while size > 1 {
            measured = area;
            DrawTextW(dc, &mut utf16, &mut measured, flags | DT_CALCRECT);
            if measured.bottom - measured.top <= area.bottom - area.top
                && measured.right - measured.left <= area.right - area.left { break; }
            size -= (size / 12).max(1);
            SelectObject(dc, text_font(size.max(1)).into());
        }
        let offset = ((area.bottom - area.top - (measured.bottom - measured.top)) / 2).max(0);
        let mut bounds = RECT { top: area.top + offset, ..area };
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(dc, &mut utf16, &mut bounds, flags | DT_END_ELLIPSIS);
        SelectObject(dc, previous);
    }
}

pub(crate) struct Surface {
    pub(crate) dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    width: i32,
    height: i32,
    id: u64,
    revision: u64,
    pixels: Option<std::ptr::NonNull<u8>>,
    patch: Option<RECT>,
}

impl Surface {
    pub(crate) fn new(target: HDC, width: i32, height: i32) -> Option<Self> {
        Self::allocate(target, width, height, false)
    }

    fn new_pixels(target: HDC, width: i32, height: i32) -> Option<Self> {
        Self::allocate(target, width, height, true)
    }

    fn allocate(target: HDC, width: i32, height: i32, mapped: bool) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(Some(target));
            if dc.is_invalid() {
                return None;
            }
            let mut pixels = std::ptr::null_mut();
            let bitmap = if mapped {
                CreateDIBSection(Some(target), &bitmap_info(width, height), DIB_RGB_COLORS,
                    &mut pixels, None, 0).unwrap_or_default()
            } else {
                CreateCompatibleBitmap(target, width, height)
            };
            if bitmap.is_invalid() {
                let _ = DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap.into());
            if previous.is_invalid() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                bitmap,
                previous,
                width,
                height,
                id: {
                    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                    NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                },
                revision: 0,
                pixels: std::ptr::NonNull::new(pixels.cast()),
                patch: None,
            })
        }
    }

    fn fits(&self, width: i32, height: i32) -> bool {
        self.width == width && self.height == height
    }

    pub(crate) fn copy_to(&self, dc: HDC, to: RECT, x: i32, y: i32) {
        unsafe {
            let _ = BitBlt(
                dc,
                to.left,
                to.top,
                to.right - to.left,
                to.bottom - to.top,
                Some(self.dc),
                x,
                y,
                SRCCOPY,
            );
        }
    }

    fn stretch_to(&self, dc: HDC, to: RECT) {
        unsafe {
            // Interactive scaling uses the cached surface. Once the view settles,
            // prepare_page_surface rebuilds the visible region with HALFTONE.
            SetStretchBltMode(dc, COLORONCOLOR);
            let _ = StretchBlt(
                dc,
                to.left,
                to.top,
                to.right - to.left,
                to.bottom - to.top,
                Some(self.dc),
                0,
                0,
                self.width,
                self.height,
                SRCCOPY,
            );
        }
    }
}

// Localize only the known uncompressed synthetic fixture headers, not musical
// content or user files. Equal-length replacement maintains the PDF offsets.
#[cfg(test)]
fn qa_english_pdf(folder: &std::path::Path) -> PathBuf {
    let source = PathBuf::from(std::env::var_os("SCOREDRAW_QA_PDF").expect("synthetic QA PDF"));
    let destination = folder.join("Concert program.pdf");
    let mut bytes = std::fs::read(source).unwrap();
    let old = b"BRANO A - PAGINA";
    let new = b"SCORE A - PAGE  ";
    assert_eq!(old.len(), new.len());
    let mut replaced = 0;
    for offset in 0..=bytes.len().saturating_sub(old.len()) {
        if &bytes[offset..offset+old.len()] == old {
            bytes[offset..offset+old.len()].copy_from_slice(new);
            replaced += 1;
        }
    }
    assert_eq!(replaced, 4);
    std::fs::write(&destination, bytes).unwrap();
    destination
}

// Opt-in native component snapshots for layout QA; not a desktop screenshot.
#[cfg(test)]
pub(crate) fn render_qa_preview(path:&std::path::Path,width:i32,height:i32,draw:impl FnOnce(HDC)){
    let _drawing=canvas::Startup::new().unwrap();
    let target=unsafe{GetDC(None)};
    let surface=Surface::new_pixels(target,width,height).unwrap();
    unsafe{ReleaseDC(None,target);}
    fill(surface.dc,RECT{left:0,top:0,right:width,bottom:height},BACKGROUND);
    draw(surface.dc);
    let _=unsafe{GdiFlush()};
    let len=(width*height*4)as usize;
    let pixels=unsafe{std::slice::from_raw_parts(surface.pixels.unwrap().as_ptr(),len)};
    let mut bmp=Vec::with_capacity(len+54);
    bmp.extend_from_slice(b"BM");bmp.extend_from_slice(&((len+54)as u32).to_le_bytes());
    bmp.extend_from_slice(&[0;4]);bmp.extend_from_slice(&54u32.to_le_bytes());bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&width.to_le_bytes());bmp.extend_from_slice(&(-height).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());bmp.extend_from_slice(&(len as u32).to_le_bytes());
    bmp.extend_from_slice(&[0;16]);bmp.extend_from_slice(pixels);
    std::fs::write(path,bmp).unwrap();
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct Layout {
    client: RECT,
    viewport: RECT,
    strip: Option<chrome::Strip>,
    scale: f32,
    dpi: f32,
}

impl Layout {
    fn new(hwnd: HWND, full: bool) -> Self {
        let mut client = RECT::default();
        let dpi = unsafe {
            let _ = GetClientRect(hwnd, &mut client);
            GetDpiForWindow(hwnd).max(96) as f32 / 96.0
        };
        let scale = dpi.min((client.right as f32 / 413.0).max(0.35));
        let px = |dp: i32| (dp as f32 * scale).round() as i32;
        let strip = (!full).then(|| chrome::Strip::new(client, scale));
        let viewport = strip.map_or(client, |title| RECT {
            left: px(9),
            right: client.right - px(9),
            top: title.rect.bottom + px(7),
            bottom: client.bottom - px(9),
        });
        Self {
            client,
            viewport,
            strip,
            scale,
            dpi,
        }
    }

    fn ink_area(&self, page: RECT) -> InkArea {
        InkArea {
            page,
            viewport: self.viewport,
            dpi: self.dpi,
        }
    }

    fn save_notice(&self) -> RECT {
        let left = self.client.left + self.px(15);
        let bottom = self.client.bottom - self.px(14);
        RECT {
            left,
            right: left + self.px(206),
            top: bottom - self.px(34),
            bottom,
        }
    }

    fn px(&self, dp: i32) -> i32 {
        (dp as f32 * self.scale).round() as i32
    }


}

fn viewport_center(viewport: RECT) -> (f32, f32) {
    (
        (viewport.left + viewport.right) as f32 / 2.0,
        (viewport.top + viewport.bottom) as f32 / 2.0,
    )
}

#[derive(Clone, Copy)]
struct SceneTransition {
    started: Option<Instant>,
}

impl SceneTransition {
    fn opacity(self) -> u8 {
        let progress = self.started.map_or(0.0, |start|
            start.elapsed().as_secs_f32() / SCENE_TRANSITION_TIME.as_secs_f32());
        Self::opacity_at(progress)
    }

    fn opacity_at(progress: f32) -> u8 {
        let t = progress.clamp(0.0, 1.0);
        // Keep the dissolve visible through the middle instead of revealing most
        // of the page in the first few frames. Keep one compositing pass.
        let eased = t * t * (3.0 - 2.0 * t);
        ((1.0 - eased) * 235.0).round() as u8
    }
}

// A setlist is one continuous reading scene, even when adjacent pages come
// from different PDFs (or different ranges of the same PDF). Only opening a
// session uses the background dissolve; page navigation keeps the outgoing
// frame/ink until the next raster is ready and uses the ordinary page turn.
fn starts_new_scene(previous: Option<(u64, u32)>, next: PageKey) -> bool {
    previous.is_none_or(|(session, _)| session != next.session)
}

// Preserve the 1600 × 760 artwork ratio, including on narrow portrait screens.
fn splash_bounds(viewport: RECT, max_width: i32) -> RECT {
    let width = (viewport.right - viewport.left).max(0);
    let height = (viewport.bottom - viewport.top).max(0);
    let w = (width * 9 / 10).min(height * 9 / 10 * 40 / 19).min(max_width);
    let h = w * 19 / 40;
    let x = viewport.left + (width - w) / 2;
    let y = viewport.top + (height - h) / 2;
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

fn fit(frame: &Frame, bounds: RECT) -> RECT {
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let scale = (width as f32 / frame.width as f32).min(height as f32 / frame.height as f32);
    let w = (frame.width as f32 * scale).round() as i32;
    let h = (frame.height as f32 * scale).round() as i32;
    let x = bounds.left + (width - w) / 2;
    let y = bounds.top + (height - h) / 2;
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn render_dimension(px: i32) -> u32 {
    let px = px.clamp(1, 3072) as u32;
    px.div_ceil(128).max(2) * 128
}

fn scene_update_covers_viewport(hwnd: HWND, viewport: RECT) -> bool {
    if viewport.right <= viewport.left || viewport.bottom <= viewport.top { return false; }
    unsafe {
        let update = CreateRectRgn(0, 0, 0, 0);
        let missing = CreateRectRgnIndirect(&viewport);
        let covers = !update.is_invalid() && !missing.is_invalid()
            && GetUpdateRgn(hwnd, update, false) != RGN_ERROR
            && CombineRgn(Some(missing), Some(missing), Some(update), RGN_DIFF) == NULLREGION;
        if !update.is_invalid() { let _ = DeleteObject(HGDIOBJ(update.0)); }
        if !missing.is_invalid() { let _ = DeleteObject(HGDIOBJ(missing.0)); }
        covers
    }
}

fn repaint(hwnd: HWND) {
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

fn repaint_rect(hwnd: HWND, rect: RECT) {
    if rect.right > rect.left && rect.bottom > rect.top {
        let _ = unsafe { InvalidateRect(Some(hwnd), Some(&rect), false) };
    }
}

fn intersect(a: RECT, b: RECT) -> Option<RECT> {
    let rect = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

fn union(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

fn offset(rect: RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: rect.left + dx,
        top: rect.top + dy,
        right: rect.right + dx,
        bottom: rect.bottom + dy,
    }
}

fn with_clip(dc: HDC, clip: RECT, draw: impl FnOnce()) {
    if let Some(context) = canvas::native::current(dc) {
        context.push_clip(clip);
        draw();
        context.pop_clip();
        return;
    }
    unsafe {
        let saved = SaveDC(dc);
        if saved != 0 {
            IntersectClipRect(dc, clip.left, clip.top, clip.right, clip.bottom);
        }
        draw();
        if saved != 0 {
            let _ = RestoreDC(dc, saved);
        }
    }
}

fn request_file_picker(hwnd: HWND) {
    post(hwnd, PICK_PDF);
}

fn post(hwnd: HWND, message: u32) {
    let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) };
}

pub(crate) fn inside(rect: RECT, p: POINT) -> bool {
    p.x >= rect.left && p.x < rect.right && p.y >= rect.top && p.y < rect.bottom
}

pub(crate) fn point_from_mouse(data: LPARAM) -> POINT {
    POINT {
        x: data.0 as i16 as i32,
        y: (data.0 >> 16) as i16 as i32,
    }
}

fn pointer_position(hwnd: HWND, id: u32) -> Option<POINT> {
    let mut pointer = POINTER_INFO::default();
    unsafe {
        GetPointerInfo(id, &mut pointer).ok()?;
        let mut point = pointer.ptPixelLocation;
        let _ = ScreenToClient(hwnd, &mut point);
        Some(point)
    }
}

fn bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(crate) fn draw_bitmap(dc: HDC, rect: RECT, frame: &Frame) {
    let info = bitmap_info(frame.width, frame.height);
    unsafe {
        SetStretchBltMode(dc, HALFTONE);
        StretchDIBits(
            dc,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            0,
            0,
            frame.width,
            frame.height,
            Some(frame.pixels.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

pub(crate) fn fill(dc: HDC, rect: RECT, color: COLORREF) {
    if let Some(context) = canvas::native::current(dc) {
        context.fill(rect, color);
        return;
    }
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

pub(crate) fn text(dc: HDC, rect: RECT, label: &str, color: COLORREF, size: i32) {
    draw_text(dc, rect, label, color, size, false, DT_CENTER);
}

pub(crate) fn text_left(dc: HDC, rect: RECT, label: &str, color: COLORREF, size: i32) {
    draw_text(dc, rect, label, color, size, false, DT_LEFT);
}

pub(crate) fn text_style(dc: HDC, rect: RECT, label: &str, color: COLORREF, size: i32, style: TextStyle) {
    draw_text_styled(dc, rect, label, color, size, false, DT_CENTER, style);
}

pub(crate) fn text_left_style(dc: HDC, rect: RECT, label: &str, color: COLORREF, size: i32, style: TextStyle) {
    draw_text_styled(dc, rect, label, color, size, false, DT_LEFT, style);
}

#[derive(Default)]
struct TextFonts(HashMap<(i32, TextStyle), HFONT>);

impl Drop for TextFonts {
    fn drop(&mut self) {
        for font in self.0.values() {
            let _ = unsafe { DeleteObject((*font).into()) };
        }
    }
}

thread_local! {
    static TEXT_FONTS: RefCell<TextFonts> = RefCell::default();
}

fn text_font(height: i32) -> HFONT { text_font_styled(height, TextStyle::Regular) }

pub(crate) fn text_font_styled(height: i32, style: TextStyle) -> HFONT {
    TEXT_FONTS.with(|fonts| {
        *fonts.borrow_mut().0.entry((height, style)).or_insert_with(|| unsafe {
            CreateFontW(
                -height, 0, 0, 0, style.weight(), style.italic() as u32, 0, 0, DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32, w!("Segoe UI"),
            )
        })
    })
}

fn draw_text(dc: HDC, rect: RECT, label: &str, color: COLORREF, size: i32, fit: bool, alignment: DRAW_TEXT_FORMAT) {
    draw_text_styled(dc, rect, label, color, size, fit, alignment, TextStyle::Regular);
}

fn draw_text_styled(
    dc: HDC,
    mut rect: RECT,
    label: &str,
    color: COLORREF,
    size: i32,
    fit: bool,
    alignment: DRAW_TEXT_FORMAT,
    style: TextStyle,
) {
    // An empty Vec has no backing buffer to pass to DrawTextW.
    if label.is_empty() || rect.right <= rect.left || size < 1 {
        return;
    }
    if let Some(context) = canvas::native::current(dc) {
        context.text(rect, label, color, size, fit, alignment == DT_CENTER, style);
        return;
    }
    let mut utf16: Vec<u16> = label.encode_utf16().collect();
    unsafe {
        let mut font_size = size;
        let prior = SelectObject(dc, text_font_styled(font_size, style).into());
        if fit {
            let mut extent = SIZE::default();
            let width = (rect.right - rect.left - 3).max(1);
            while font_size > 1
                && GetTextExtentPoint32W(dc, &utf16, &mut extent).as_bool()
                && extent.cx > width
            {
                font_size = (font_size * width / extent.cx).clamp(1, font_size - 1);
                SelectObject(dc, text_font_styled(font_size, style).into());
            }
        }
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        DrawTextW(
            dc,
            &mut utf16,
            &mut rect,
            alignment
                | DT_VCENTER
                | DT_SINGLELINE
                | DT_NOPREFIX
                | if fit {
                    DRAW_TEXT_FORMAT(0)
                } else {
                    DT_END_ELLIPSIS
                },
        );
        SelectObject(dc, prior);
    }
}

pub(crate) fn rounded(dc: HDC, rect: RECT, color: COLORREF, round: i32) {
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    if let Some(canvas) = Canvas::new(dc)
        && canvas.rounded_rectangle(rect, round, canvas::argb(color, 255))
    {
        return;
    }
    unsafe {
        let brush = CreateSolidBrush(color);
        let prior_brush = SelectObject(dc, brush.into());
        let prior_pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let _ = RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            round,
            round,
        );
        SelectObject(dc, prior_pen);
        SelectObject(dc, prior_brush);
        let _ = DeleteObject(brush.into());
    }
}

fn draw_scrollbar(dc: HDC, bar: overlay::Scrollbar, scale: f32) {
    let width = (6.0 * scale).round().max(3.0) as i32;
    let left = (bar.track.left + bar.track.right - width) / 2;
    let track = RECT { left, right: left + width, ..bar.track };
    rounded(dc, track, MENU_BORDER, width);
    rounded(dc, RECT { top: bar.thumb.top, bottom: bar.thumb.bottom, ..track }, MUTED, width);
}

fn button(dc: HDC, rect: RECT, label: &str, primary: bool, scale: f32) {
    let background = if primary { ACCENT } else { SURFACE };
    let foreground = if primary { BACKGROUND } else { TEXT };
    let round = (scale * 25.0).round() as i32;
    rounded(dc, rect, background, round);
    let size = if label.chars().count() == 1 {
        25.0
    } else {
        15.0
    };
    text(dc, rect, label, foreground, (size * scale).round() as i32);
}

fn icon_button(dc: HDC, rect: RECT, icon: Glyph, enabled: bool, scale: f32) {
    rounded(
        dc,
        rect,
        if enabled { SURFACE } else { PANEL },
        (19.0 * scale).round() as i32,
    );
    icons::draw(
        dc,
        icon,
        rect,
        20.0 * scale,
        if enabled { TEXT } else { MENU_BORDER },
    );
}

/// Draw a single color ring as an opaque outer silhouette and inset fill.
/// Avoid stroking over a filled outer edge, which can produce a second pale
/// antialiased rim. This keeps both backends and all radial discs consistent.
fn draw_radial_disc(canvas: &Canvas, rect: RECT, fill: COLORREF, border: COLORREF, width: f32) {
    canvas.ellipse(rect, canvas::argb(border, 255), 0, 0.0);
    let inset = width.round().max(1.0) as i32;
    let inner = RECT { left: rect.left + inset, top: rect.top + inset,
        right: rect.right - inset, bottom: rect.bottom - inset };
    if inner.left < inner.right && inner.top < inner.bottom {
        canvas.ellipse(inner, canvas::argb(fill, 255), 0, 0.0);
    }
}

fn radial_tint(command: Command) -> COLORREF {
    COLORREF(match command {
        Command::Tool(Tool::Pen) => 0xffae63,
        Command::Tool(Tool::Highlighter) => 0x4bceff,
        Command::Tool(Tool::Eraser) => 0xa673ff,
        Command::Tool(Tool::Select) => 0xa4e25a,
        Command::Tool(Tool::Staff) => 0xffa0bb,
        Command::Tool(Tool::Rectangle) | Command::Shapes => 0x70dcce,
        Command::Metronome => 0x569cff,
        Command::Tuner => 0xe4d94a,
        _ => ACCENT.0,
    })
}

fn blend_color(base: COLORREF, tint: COLORREF, percent: u32) -> COLORREF {
    let channel = |shift: u32| {
        let a = (base.0 >> shift) & 255;
        let b = (tint.0 >> shift) & 255;
        ((a * (100 - percent) + b * percent) / 100) << shift
    };
    COLORREF(channel(0) | channel(8) | channel(16))
}

fn circle(dc: HDC, rect: RECT, color: COLORREF, border: COLORREF, width: f32) {
    if let Some(canvas) = Canvas::new(dc) {
        canvas.ellipse(
            rect,
            canvas::argb(color, 255),
            canvas::argb(border, 255),
            width,
        );
    }
}

pub(crate) fn choose_files(hwnd: HWND, multiple: bool) -> Result<Vec<PathBuf>> {
    unsafe {
        let picker: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut options = picker.GetOptions()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM;
        if multiple {
            options |= FOS_ALLOWMULTISELECT;
        }
        picker.SetOptions(options)?;
        picker.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: trw!("Spartiti PDF", "PDF scores"),
            pszSpec: w!("*.pdf"),
        }])?;
        if let Err(error) = picker.Show(Some(hwnd)) {
            if error.code().0 == 0x800704c7u32 as i32 {
                return Ok(Vec::new());
            }
            return Err(error);
        }
        let items = picker.GetResults()?;
        let mut paths = Vec::new();
        for index in 0..items.GetCount()? {
            let raw = items.GetItemAt(index)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = OsString::from_wide(raw.as_wide());
            CoTaskMemFree(Some(raw.0.cast()));
            paths.push(PathBuf::from(path));
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdi_typography_weights_and_italic_are_distinct_and_cached() {
        let styles=[TextStyle::Regular,TextStyle::Medium,TextStyle::Semibold,TextStyle::Italic];
        let mut fonts=Vec::new();
        for style in styles {
            let font=text_font_styled(18,style);
            let mut description=LOGFONTW::default();
            let read=unsafe{GetObjectW(font.into(),size_of::<LOGFONTW>() as i32,Some((&raw mut description).cast()))};
            assert_ne!(read,0);
            assert_eq!(description.lfWeight,style.weight());
            assert_eq!(description.lfItalic != 0,style.italic());
            assert!(!fonts.contains(&font));
            assert_eq!(text_font_styled(18,style),font);
            fonts.push(font);
        }
    }

    #[test]
    fn radial_disc_uses_one_opaque_border_with_inset_fill() {
        let _drawing = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let frame = Surface::new_pixels(screen, 120, 100).unwrap();
        unsafe { ReleaseDC(None, screen); }
        fill(frame.dc, RECT { right: 120, bottom: 100, ..Default::default() }, COLORREF(0xffffff));
        let canvas = Canvas::new(frame.dc).unwrap();
        let hub_border = blend_color(ACCENT, BACKGROUND, 24);
        let pen = radial_tint(Command::Tool(Tool::Pen));
        draw_radial_disc(&canvas, RECT { left: 10, top: 20, right: 60, bottom: 70 }, ACCENT, hub_border, 2.2);
        draw_radial_disc(&canvas, RECT { left: 70, top: 20, right: 110, bottom: 70 }, PANEL, pen, 2.4);
        drop(canvas);
        unsafe { let _ = GdiFlush(); }
        let pixel = |x, y| unsafe { GetPixel(frame.dc, x, y) };
        assert_eq!(pixel(11, 45), hub_border);
        assert_eq!(pixel(18, 45), ACCENT);
        assert_eq!(pixel(71, 45), pen);
        assert_eq!(pixel(77, 45), PANEL);
        assert_eq!(pixel(7, 45), COLORREF(0xffffff));
    }

    #[test]
    fn gdi_radial_shadow_fades_smoothly_to_the_background() {
        let _drawing = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let frame = Surface::new_pixels(screen, 144, 144).unwrap();
        unsafe { ReleaseDC(None, screen); }
        let bounds = RECT { right: 144, bottom: 144, ..Default::default() };
        fill(frame.dc, bounds, COLORREF(0xffffff));
        let canvas = Canvas::new(frame.dc).unwrap();
        assert!(canvas.soft_shadow(RECT { left: 32, top: 32, right: 112, bottom: 112 }, 0.75));
        drop(canvas);
        unsafe { let _ = GdiFlush(); }
        let samples: Vec<_> = (102..=113).map(|x| unsafe { GetPixel(frame.dc, x, 72).0 & 255 }).collect();
        assert!(samples[0] < 235 && *samples.last().unwrap() == 255, "{:?}", samples);
        assert!(samples.windows(2).all(|pair| pair[0] <= pair[1]), "{:?}", samples);
        assert!(samples.windows(2).filter(|pair| pair[0] != pair[1]).count() >= 7, "{:?}", samples);
    }

    #[test]
    #[ignore = "native visual preview"]
    fn render_radial_menu_preview() {
        crate::language::apply(crate::language::LanguagePreference::English);
        let folder = std::path::PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
        let area = RECT { right: 420, bottom: 420, ..Default::default() };
        let key = PageKey { session: 1, index: 0, width: 4, height: 5 };
        let mut reader = Reader { session: 1, tool: Tool::Pen,
            visible: Some((key, Arc::new(Frame { width: 4, height: 5, pixels: vec![255; 80] }))),
            ..Default::default() };
        reader.radial.present_document(area, 1.0, &[]);
        let hub = reader.radial.hub(area, 1.0);
        let point = POINT { x: (hub.left + hub.right) / 2, y: (hub.top + hub.bottom) / 2 };
        assert!(reader.radial.begin(area, 1.0, 1, point));
        reader.radial.finish(area, 1.0, 1, point);
        for _ in 0..15 { reader.radial.reset_frame_time(); reader.radial.tick(area, 1.0, &[]); }
        assert_eq!(reader.radial.hub_icon_poses().0.alpha, 255);
        assert!(reader.radial.begin(area, 1.0, 2, point));
        reader.radial.finish(area, 1.0, 2, point);
        render_qa_preview(&folder.join("radial-transition.bmp"), 1260, 420, |dc| {
            for (panel, frames) in [(0, 0), (1, 5), (2, 10)] {
                for _ in 0..frames { reader.radial.reset_frame_time(); reader.radial.tick(area, 1.0, &[]); }
                let left = panel * 420;
                let viewport = RECT { left, right: left + 420, ..area };
                fill(dc, RECT { left: left + 8, top: 8, right: left + 290, bottom: 412 }, COLORREF(0x00ffffff));
                let layout = Layout { client: viewport, viewport, strip: None, scale: 1.0, dpi: 1.0 };
                reader.draw_radial(dc, &layout, viewport, &SaveStatus::Idle);
            }
        });
        assert_eq!(reader.radial.hub_icon_poses().1.alpha, 255);
        let fixture = qa_english_pdf(&folder);
        let _lock = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
        let engine = crate::pdf::open_engine().unwrap();
        let score = crate::pdf::Score::open(&engine, &fixture, 0).unwrap();
        let page = score.render_page(0, 462, 444).unwrap();
        render_qa_preview(&folder.join("radial-open.bmp"), 650, 460, |dc| {
            let viewport = RECT { right: 650, bottom: 460, ..Default::default() };
            let page_area = RECT { left: 8, top: 8, right: 470, bottom: 452 };
            draw_bitmap(dc, fit(&page, page_area), &page);
            let layout = Layout { client: viewport, viewport, strip: None, scale: 1.0, dpi: 1.0 };
            reader.draw_radial(dc, &layout, viewport, &SaveStatus::Idle);
        });
    }

    #[test]
    fn late_appearance_frames_cannot_replace_the_latest_page_revision() {
        let (tx, rx) = mpsc::channel();
        let key = PageKey {session: 7,index: 2,width: 20,height: 20};
        let stale_session = PageKey {session: 6,..key};
        let old = Arc::new(Frame {width: 20,height: 20,pixels: vec![111;1600]});
        let latest = Arc::new(Frame {width: 20,height: 20,pixels: vec![222;1600]});
        let mut reader = Reader {
            session: 7, responses: Some(rx), queued: vec![key],
            appearance_changes: HashMap::from([(2,(4,Vec::new()))]),
            ..Reader::default()
        };
        tx.send(Response::AppearanceRendered(stale_session,4,Ok(old.clone()))).unwrap();
        tx.send(Response::AppearanceRendered(key,3,Ok(old.clone()))).unwrap();
        tx.send(Response::Rendered(key,old)).unwrap();
        reader.receive(HWND::default());
        assert!(reader.cache.is_empty());
        assert_eq!(reader.queued,vec![key]);
        tx.send(Response::AppearanceRendered(key,4,Ok(latest.clone()))).unwrap();
        reader.receive(HWND::default());
        assert!(Arc::ptr_eq(&reader.cache[&key],&latest));
        assert!(reader.queued.is_empty());
    }


    #[test]
    fn executable_embeds_separate_icons_for_the_app_and_pdfs() {
        let module = unsafe { GetModuleHandleW(None) }.unwrap();
        let icon = |id| {
            unsafe {
                LoadImageW(
                    Some(HINSTANCE(module.0)),
                    PCWSTR(std::ptr::without_provenance(id)),
                    IMAGE_ICON,
                    48,
                    48,
                    LR_SHARED,
                )
            }
            .unwrap()
        };
        assert_ne!(icon(101), icon(102));
    }

    #[test]
    fn zoomed_ink_reuses_the_scaled_viewport_and_saved_marks() {
        let drawing = canvas::Startup::new().unwrap();
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        let viewport = RECT {
            left: 0,
            top: 0,
            right: 240,
            bottom: 300,
        };
        let layout = Layout {
            client: viewport,
            viewport,
            strip: None,
            scale: 1.0,
            dpi: 1.0,
        };
        let key = PageKey {
            session: 1,
            index: 0,
            width: 400,
            height: 500,
        };
        let mut reader = Reader {
            session: key.session,
            visible: Some((
                key,
                Arc::new(Frame {
                    width: 4,
                    height: 5,
                    pixels: vec![255; 80],
                }),
            )),
            ..Reader::default()
        };
        let frame = reader.editable_frame().unwrap();
        reader.view.transform(
            fit(frame, viewport),
            viewport,
            (120.0, 150.0),
            (120.0, 150.0),
            3.0,
        );
        let bounds = reader
            .view
            .bounds(fit(reader.editable_frame().unwrap(), viewport), viewport);

        let scratch = crate::data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        reader
            .ink
            .bind(Some(scratch.0.join("zoom.json")), &saver)
            .unwrap();
        reader.ink.begin(
            1,
            bounds,
            POINT { x: 100, y: 120 },
            0.55,
            Tool::Pen,
            &reader.settings,
        );
        reader.ink.cancel_contact();
        reader.prepare_page_surface(dc, &layout);
        let page = reader.page_surface.as_ref().unwrap();
        assert_eq!(page.clip, viewport);
        assert!(page.raster.fits(240, 300));
        let raster = page.raster.bitmap;
        let composite = page.composite.as_ref().unwrap().bitmap;
        let ink_version = page.ink_version;

        reader.ink.begin(
            2,
            bounds,
            POINT { x: 145, y: 155 },
            0.75,
            Tool::Pen,
            &reader.settings,
        );
        reader
            .ink
            .contact_update(2, bounds, POINT { x: 169, y: 160 });
        reader.prepare_page_surface(dc, &layout);
        let page = reader.page_surface.as_ref().unwrap();
        assert_eq!(page.raster.bitmap, raster);
        assert_eq!(page.composite.as_ref().unwrap().bitmap, composite);
        assert_eq!(page.ink_version, ink_version);

        reader.ink.cancel_contact();
        reader.prepare_page_surface(dc, &layout);
        let page = reader.page_surface.as_ref().unwrap();
        assert_eq!(page.raster.bitmap, raster);
        assert_eq!(page.composite.as_ref().unwrap().bitmap, composite);
        assert_eq!(page.ink_version.unwrap().append_from(ink_version), Some(1));
        let composite = page.composite.as_ref().unwrap();
        assert!(composite.pixels.is_some());
        let patch = composite.patch.expect("an appended stroke only updates its bounding region");
        assert!(patch.right - patch.left < viewport.right - viewport.left);
        assert!(patch.bottom - patch.top < viewport.bottom - viewport.top);
        let committed = page.ink_version;
        reader.ink.undo();
        reader.prepare_page_surface(dc, &layout);
        let page = reader.page_surface.as_ref().unwrap();
        assert_eq!(page.ink_version.unwrap().count, 1);
        assert_eq!(page.ink_version.unwrap().append_from(committed), None);

        reader.view_moving = true;
        reader.prepare_page_surface(dc, &layout);
        let preview = reader.page_surface.as_ref().unwrap();
        assert_eq!(preview.bounds, preview.clip);
        assert!(preview.raster.fits(preview.frame.width, preview.frame.height));
        let preview_bounds = preview.bounds;
        let preview_bitmap = preview.composite.as_ref().unwrap().bitmap;
        for factor in [0.8, 1.1, 1.15, 0.6] {
            reader
                .view
                .transform(viewport, viewport, (125.0, 135.0), (130.0, 128.0), factor);
            reader.prepare_page_surface(dc, &layout);
            let preview = reader.page_surface.as_ref().unwrap();
            assert_eq!(preview.bounds, preview_bounds);
            assert_eq!(preview.composite.as_ref().unwrap().bitmap, preview_bitmap);
        }
        reader.view_moving = false;
        let detail = PageKey { width: key.width * 2, height: key.height * 2, ..key };
        reader.desired = Some(detail);
        reader.queued.push(detail);
        reader.prepare_page_surface(dc, &layout);
        assert_eq!(
            reader.page_surface.as_ref().unwrap().composite.as_ref().unwrap().bitmap,
            preview_bitmap
        );
        reader.queued.clear();
        reader.prepare_page_surface(dc, &layout);
        let settled = reader.page_surface.as_ref().unwrap();
        assert_eq!(settled.bounds, reader.view.bounds(viewport, viewport));
        assert_eq!(reader.parked_motion_surface.as_ref().unwrap().composite.as_ref().unwrap().bitmap, preview_bitmap);
        let parked_revision = reader.parked_motion_surface.as_ref().unwrap().composite.as_ref().unwrap().revision;
        let bounds = settled.bounds;
        reader.ink.begin(3, bounds, POINT { x: 120, y: 145 }, 0.6, Tool::Pen, &reader.settings);
        reader.ink.cancel_contact();
        reader.prepare_page_surface(dc, &layout);
        reader.view_moving = true;
        reader.prepare_page_surface(dc, &layout);
        let moved = reader.page_surface.as_ref().unwrap();
        let texture = moved.composite.as_ref().unwrap();
        assert_eq!(texture.bitmap, preview_bitmap);
        assert_eq!(texture.revision, parked_revision + 1);
        assert!(texture.patch.is_some());
        assert_eq!(moved.ink_version, Some(reader.ink.layer_version()));

        // Undo is not an append: redraw the retained bitmap and invalidate the whole texture.
        reader.view_moving = false;
        reader.prepare_page_surface(dc, &layout);
        reader.ink.undo();
        reader.view_moving = true;
        reader.prepare_page_surface(dc, &layout);
        let updated = reader.page_surface.as_ref().unwrap();
        assert_eq!(updated.ink_version.unwrap().count, 1);
        assert!(updated.composite.as_ref().unwrap().patch.is_none());

        // Replacing a PDF frame at the same size still invalidates both caches.
        reader.view_moving = false;
        reader.prepare_page_surface(dc, &layout);
        let (_, new_frame) = reader.visible.as_mut().unwrap();
        *new_frame = Arc::new(Frame { width: 4, height: 5, pixels: vec![192; 80] });
        reader.view_moving = true;
        reader.prepare_page_surface(dc, &layout);
        assert!(reader.parked_motion_surface.is_none());
        let current = reader.page_surface.as_ref().unwrap();
        assert!(Arc::ptr_eq(&current.frame, &reader.visible.as_ref().unwrap().1));

        drop(reader);
        assert!(unsafe { DeleteDC(dc) }.as_bool());
        drop(drawing);
    }

    #[test]
    fn full_page_copy_keeps_top_down_rgb_and_replaces_reused_pixels() {
        let _drawing = canvas::Startup::new().unwrap();
        let dc = unsafe { GetDC(None) };
        let rect = RECT { right: 2, bottom: 2, ..Default::default() };
        let make_frame = |pixels| Arc::new(Frame { width: 2, height: 2, pixels });
        let page = PageSurface::new(dc, make_frame(vec![
            1, 2, 3, 255, 4, 5, 6, 255,
            7, 8, 9, 255, 10, 11, 12, 255,
        ]), rect, rect, None).unwrap();
        assert_eq!(rgb(&page.raster), [[1, 2, 3], [4, 5, 6], [7, 8, 9], [10, 11, 12]]);
        let bitmap = page.raster.bitmap;
        let next = PageSurface::new(dc, make_frame(vec![88; 16]), rect, rect, Some(page)).unwrap();
        assert_eq!(next.raster.bitmap, bitmap);
        assert_eq!(rgb(&next.raster), [[88; 3]; 4]);
        drop(next);
        assert_ne!(unsafe { ReleaseDC(None, dc) }, 0);
    }

    #[test]
    fn offscreen_appends_keep_the_visible_texture_unchanged() {
        let _drawing = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let raster = Arc::new(Frame { width: 4, height: 5, pixels: vec![255; 80] });
        let page = RECT { right: 800, bottom: 900, ..Default::default() };
        let clip = RECT { right: 240, bottom: 300, ..Default::default() };
        let mut surface = PageSurface::new(screen, raster, page, clip, None).unwrap();
        let scratch = crate::data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        let mut ink = Ink::default();
        ink.bind(Some(scratch.0.join("offscreen.json")), &saver).unwrap();
        for (i, x) in [120, 600, 150].into_iter().enumerate() {
            assert!(ink.begin(i as u32 + 1, page, POINT { x, y: 145 }, 0.6, Tool::Pen, &Settings::default()));
            ink.cancel_contact();
            surface.update_marks(screen, &ink);
            let texture = surface.composite.as_ref().unwrap();
            assert_eq!(texture.revision, if i < 2 { 1 } else { 2 });
            assert_eq!(surface.ink_version, Some(ink.layer_version()));
        }
        let patch = surface.composite.as_ref().unwrap().patch.unwrap();
        assert!(patch.left > 120 && patch.right < 240);
        drop(surface);
        unsafe { ReleaseDC(None, screen) };
    }

    // Run with: cargo test --release benchmark_pan_preparation -- --ignored --nocapture
    #[test]
    #[ignore = "manual timing on Windows"]
    fn benchmark_pan_preparation() {
        let _drawing = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let viewport = RECT { right: 1080, bottom: 1440, ..Default::default() };
        let layout = Layout { client: viewport, viewport, strip: None, scale: 1.0, dpi: 1.0 };
        let key = PageKey { session: 1, index: 0, width: 1920, height: 2560 };
        let frame = Arc::new(Frame {
            width: key.width as i32,
            height: key.height as i32,
            pixels: vec![248; (key.width * key.height * 4) as usize],
        });
        let mut reader = Reader {
            visible: Some((key, frame.clone())),
            ..Reader::default()
        };
        let base = fit(&frame, viewport);
        reader.view.transform(base, viewport, (540.0, 720.0), (540.0, 720.0), 2.4);
        let scratch = crate::data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        reader.ink.bind(Some(scratch.0.join("benchmark.json")), &saver).unwrap();
        let bounds = reader.view.bounds(base, viewport);
        for id in 1..=144 {
            let x = 130 + id as i32 % 12 * 65;
            let y = 150 + id as i32 / 12 * 75;
            reader.ink.begin(id, bounds, POINT { x, y }, 0.6, Tool::Pen, &reader.settings);
            for j in 1..18 {
                reader.ink.contact_update(id, bounds, POINT { x: x + j * 2, y: y + j % 4 });
            }
            reader.ink.cancel_contact();
        }
        let mut times = [Vec::new(), Vec::new()];
        reader.prepare_page_surface(screen, &layout);
        for id in 200..225 {
            let warm = (id % 2) as usize;
            if warm == 0 { reader.parked_motion_surface = None; }
            let bounds = reader.view.bounds(base, viewport);
            reader.ink.begin(id, bounds, POINT { x: 467, y: 548 }, 0.6, Tool::Pen, &reader.settings);
            reader.ink.contact_update(id, bounds, POINT { x: 504, y: 551 });
            reader.ink.cancel_contact();
            reader.prepare_page_surface(screen, &layout);
            reader.view.transform(base, viewport, (540.0, 720.0), (550.0 - 20.0 * warm as f32, 720.0), 1.0);
            reader.view_moving = true;
            let started = Instant::now();
            reader.prepare_page_surface(screen, &layout);
            assert!(unsafe { GdiFlush() }.as_bool());
            let elapsed = started.elapsed().as_secs_f64() * 1000.0;
            if id != 200 { times[warm].push(elapsed); }
            reader.view_moving = false;
            reader.prepare_page_surface(screen, &layout);
        }
        for (samples, name) in times.iter_mut().zip(["discarded", "retained"]) {
            samples.sort_by(f64::total_cmp);
            println!("{name}: median {:.2} ms, slowest {:.2} ms", samples[samples.len() / 2], samples[samples.len() - 1]);
        }
        drop(reader);
        assert_ne!(unsafe { ReleaseDC(None, screen) }, 0);
    }

    fn rgb(surface: &Surface) -> Vec<[u8; 3]> {
        assert!(unsafe { GdiFlush() }.as_bool());
        let bytes = unsafe { std::slice::from_raw_parts(
            surface.pixels.unwrap().as_ptr(),
            (surface.width * surface.height * 4) as usize,
        ) };
        bytes.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect()
    }

    #[test]
    fn styles_survive_writing_zoom_undo_and_redo() {
        let _drawing = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let viewport = RECT { right: 240, bottom: 300, ..Default::default() };
        let layout = Layout { client: viewport, viewport, strip: None, scale: 1.0, dpi: 1.0 };
        let frame = Arc::new(Frame { width: 240, height: 300, pixels: vec![255; 240 * 300 * 4] });
        let key = PageKey { session: 1, index: 0, width: 256, height: 384 };
        let scratch = crate::data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        for tool in [Tool::Pen, Tool::Highlighter, Tool::Staff, Tool::Rectangle] {
            for zoom in [1.0, 2.0, 3.0, 4.0] {
                for width in [0.0005, 0.008, 0.06] {
                    for opacity in [0, 96, 255] {
                        let style = crate::data::Style { color: 0, opacity, width };
                        let settings = Settings { pen: style, highlighter: style, staff: style, rectangle: style, ..Settings::default() };
                        let mut reader = Reader {
                            session: key.session, total: 1, visible: Some((key, frame.clone())), tool, settings, ..Reader::default()
                        };
                        reader.ink.bind(Some(scratch.0.join("style.json")), &saver).unwrap();
                        let mid = (120.0, 150.0);
                        reader.view.transform(viewport, viewport, mid, mid, zoom);
                        let bounds = reader.view.bounds(viewport, viewport);
                        assert!(reader.ink.begin(1, bounds, POINT { x: 65, y: 125 }, 0.35, tool, &settings));
                        for j in 1..=16 {
                            reader.ink.contact_update(1, bounds, POINT { x: 65 + j * 7, y: 125 + j * 2 });
                        }
                        reader.prepare_page_surface(screen, &layout);
                        assert_eq!(reader.ink.layer_version().count, 0);
                        let surface = Surface::new_pixels(screen, 240, 300).unwrap();
                        fill(surface.dc, viewport, COLORREF(0x00ff_ffff));
                        reader.ink.draw_live(surface.dc, layout.ink_area(bounds), viewport, tool);
                        let live = rgb(&surface);
                        assert_eq!(live.iter().any(|p| *p != [255; 3]), opacity != 0, "{tool:?} {zoom} {width} {opacity}");

                        reader.ink.complete_contact();
                        reader.prepare_page_surface(screen, &layout);
                        let first = rgb(reader.page_surface.as_ref().unwrap().composite.as_ref().unwrap());
                        assert_eq!(first, live, "live differs from committed: {tool:?} {zoom} {width} {opacity}");

                        // Exercise the new view before idle/quality refresh, then return to the same viewport.
                        reader.view.transform(viewport, viewport, mid, (123.0, 149.0), if zoom == 4.0 { 0.8 } else { 1.2 });
                        reader.view_moving = true;
                        reader.prepare_page_surface(screen, &layout);
                        assert_eq!(reader.page_surface.as_ref().unwrap().ink_version, Some(reader.ink.layer_version()));
                        reader.view = View::default();
                        reader.view.transform(viewport, viewport, mid, mid, zoom);
                        reader.view_moving = false;
                        reader.prepare_page_surface(screen, &layout);
                        assert_eq!(rgb(reader.page_surface.as_ref().unwrap().composite.as_ref().unwrap()), first);
                        reader.ink.undo();
                        reader.prepare_page_surface(screen, &layout);
                        assert!(reader.page_surface.as_ref().unwrap().composite.is_none());
                        reader.ink.redo();
                        reader.prepare_page_surface(screen, &layout);
                        assert_eq!(rgb(reader.page_surface.as_ref().unwrap().composite.as_ref().unwrap()), first);
                    }
                }
            }
        }
        assert_ne!(unsafe { ReleaseDC(None, screen) }, 0);
    }

    #[test]
    fn erase_and_move_recompose_only_their_affected_pixels() {
        let _drawing = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let clip = RECT { right: 400, bottom: 500, ..Default::default() };
        let bounds = offset(RECT { right: 800, bottom: 1000, ..Default::default() }, -200, -250);
        let frame = Arc::new(Frame { width: 400, height: 500, pixels: vec![255; 400 * 500 * 4] });
        let scratch = crate::data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        let mut ink = Ink::default();
        ink.bind(Some(scratch.0.join("edit.json")), &saver).unwrap();
        let settings = Settings::default();
        for (i, tool, start, end) in [
            (1, Tool::Pen, POINT { x: 50, y: 200 }, POINT { x: 115, y: 219 }),
            (2, Tool::Highlighter, POINT { x: 68, y: 201 }, POINT { x: 160, y: 203 }),
            (3, Tool::Staff, POINT { x: 250, y: 300 }, POINT { x: 360, y: 345 }),
        ] {
            assert!(ink.begin(i, bounds, start, 0.6, tool, &settings));
            ink.contact_update(i, bounds, end);
            ink.complete_contact();
        }
        let mut surface = PageSurface::new(screen, frame.clone(), bounds, clip, None).unwrap();
        surface.update_marks(screen, &ink);
        for (id, tool, start, end) in [
            (4, Tool::Eraser, POINT { x: 143, y: 203 }, POINT { x: 143, y: 203 }),
            (5, Tool::Select, POINT { x: 303, y: 320 }, POINT { x: 325, y: 343 }),
        ] {
            if tool == Tool::Select { assert!(ink.select_shape(bounds, start)); }
            let previous = rgb(surface.composite.as_ref().unwrap());
            assert!(ink.begin(id, bounds, start, 0.6, tool, &settings));
            if tool == Tool::Select { ink.contact_update(id, bounds, end); }
            surface.update_marks(screen, &ink);
            let result = surface.composite.as_ref().unwrap();
            let patch = result.patch.expect("one destructive edit updates only its region");
            assert!(patch.right - patch.left < 180 && patch.bottom - patch.top < 150);
            let mut reference = PageSurface::new(screen, frame.clone(), bounds, clip, None).unwrap();
            reference.update_marks(screen, &ink);
            let partial = rgb(result);
            // The GDI+ clip can affect antialias coverage at subpixel boundaries.
            // Compare all RGB channels with a single-level rounding tolerance.
            assert!(partial != previous);
            let full = rgb(reference.composite.as_ref().unwrap());
            assert!(partial.iter().zip(full).all(|(a, b)| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 1)));
            ink.complete_contact();
        }
        drop(surface);
        assert_ne!(unsafe { ReleaseDC(None, screen) }, 0);
    }

    #[test]
    fn immediate_zoom_and_page_turn_keep_new_ink_and_prepared_neighbors() {
        let _drawing = canvas::Startup::new().unwrap();
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw transition test"),
            WS_POPUP, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let screen = unsafe { GetDC(Some(hwnd)) };
        let layout = Layout::new(hwnd, false);
        let width = render_dimension(layout.viewport.right - layout.viewport.left);
        let height = render_dimension(layout.viewport.bottom - layout.viewport.top);
        let fit_key = PageKey { session: 1, index: 0, width, height };
        let next = PageKey { index: 1, ..fit_key };
        let alias = PageKey { index: 2, ..fit_key };
        let detail = PageKey { width: width * 2, height: height * 2, ..fit_key };
        let frame = Arc::new(Frame { width: 240, height: 300, pixels: vec![248; 240 * 300 * 4] });
        let detail_frame = Arc::new(Frame { width: 480, height: 600, pixels: vec![248; 480 * 600 * 4] });
        let scratch = crate::data::Scratch::new();
        let file = scratch.0.join("score.pdf");
        std::fs::write(&file, b"fixture for annotation file identity").unwrap();
        let (source, _) = ScoreFile::open(&file).unwrap();
        let store = Store::at(scratch.0.clone());
        let first = store.page_path(&source, 1);
        let second = store.page_path(&source, 2);
        let saver = Saver::start(None).unwrap();
        let (tx, rx) = mpsc::channel();
        let mut reader = Reader {
            session: 1, total: 3, visible: Some((fit_key, frame.clone())),
            desired: Some(detail), queued: vec![detail], responses: Some(rx),
            cache: HashMap::from([(fit_key, frame.clone()), (next, frame.clone()), (alias, frame.clone())]),
            store: Some(store), saver: Some(saver),
            scores: vec![
                ScoreInfo { title: "Test".into(), retained: None, source: Some(source.clone()), first_page: 0, count: 2,
                    pdf_start: 1, pdf_count: 2, entry: ScoreEntry::new(file.clone(), None) },
                ScoreInfo { title: "Alias".into(), retained: None, source: Some(source), first_page: 2, count: 1,
                    pdf_start: 1, pdf_count: 2, entry: ScoreEntry::new(file, Some((1, 1))) },
            ],
            ..Reader::default()
        };
        reader.ink.bind(Some(first.clone()), reader.saver.as_ref().unwrap()).unwrap();
        for (key, path) in [(next, second.clone()), (alias, first.clone())] {
            let mut ink = Ink::default();
            ink.bind(Some(path), reader.saver.as_ref().unwrap()).unwrap();
            let bounds = fit(&frame, layout.viewport);
            let mut surface = PageSurface::new(screen, frame.clone(), bounds, bounds, None).unwrap();
            surface.update_marks(screen, &ink);
            reader.prepared_neighbors.insert(key, PreparedPage { surface, ink, recovered: false });
        }
        let cached = reader.prepared_neighbors[&next].surface.raster.id;
        let mid = ((layout.viewport.left + layout.viewport.right) as f32 / 2.0,
            (layout.viewport.top + layout.viewport.bottom) as f32 / 2.0);
        reader.view.transform(fit(&frame, layout.viewport), layout.viewport, mid, mid, 2.0);
        let start = POINT { x: mid.0 as i32, y: mid.1 as i32 };
        assert!(reader.ink.begin(1, reader.page_area(hwnd).unwrap(), start, 0.6, Tool::Pen, &reader.settings));
        tx.send(Response::Rendered(detail, detail_frame)).unwrap();
        reader.receive(hwnd);
        assert!(reader.cache.contains_key(&detail));
        assert_eq!(reader.visible.as_ref().unwrap().0, fit_key);
        reader.complete_ink_contact(hwnd);
        reader.refresh(hwnd);
        assert_eq!(reader.visible.as_ref().unwrap().0, detail);
        assert_eq!(reader.ink.layer_version().count, 1);

        // Write again and turn without an intervening paint or autosave tick.
        assert!(reader.ink.begin(2, reader.page_area(hwnd).unwrap(), POINT { x: start.x + 36, ..start }, 0.4, Tool::Highlighter, &reader.settings));
        reader.complete_ink_contact(hwnd);
        reader.turn(hwnd, 1);
        assert_eq!(reader.selected, 1);
        assert_eq!(reader.visible.as_ref().unwrap().0, next);
        assert_eq!(reader.ink.path(), Some(second.as_path()));
        assert_eq!(reader.ink.layer_version().count, 0);
        assert_eq!(reader.page_surface.as_ref().unwrap().raster.id, cached);
        assert!(!reader.prepared_neighbors.contains_key(&alias));
        reader.turn(hwnd, -1);
        assert_eq!(reader.selected, 0);
        assert_eq!(reader.ink.path(), Some(first.as_path()));
        assert_eq!(reader.ink.layer_version().count, 2);
        assert_eq!(reader.view.zoom(), 1.0);
        drop(reader);
        assert_ne!(unsafe { ReleaseDC(Some(hwnd), screen) }, 0);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn setlist_crosses_pdf_boundaries_without_a_background_dissolve() {
        use lopdf::{Dictionary, Document, Object, Stream, dictionary};
        let _drawing = canvas::Startup::new().unwrap();
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw setlist transition test"),
            WS_POPUP, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let screen = unsafe { GetDC(Some(hwnd)) };
        let layout = Layout::new(hwnd, false);
        let width = render_dimension(layout.viewport.right - layout.viewport.left);
        let height = render_dimension(layout.viewport.bottom - layout.viewport.top);
        let key = |index| PageKey { session: 11, index, width, height };
        let scratch = crate::data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let mut infos = Vec::new();
        let mut frames = Vec::new();
        let mut annotation_paths = Vec::new();
        {
            let _pdfium = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
            let engine = crate::pdf::open_engine().unwrap();
            for (index, tone) in [0.2, 0.5, 0.8].into_iter().enumerate() {
                // Three actual, differently rasterised PDFs, not aliases of one score.
                let file = scratch.0.join(format!("piece-{index}.pdf"));
                let mut pdf = Document::with_version("1.4");
                let parent = pdf.new_object_id();
                let contents = pdf.add_object(Stream::new(Dictionary::new(),
                    format!("{tone} g 0 0 220 300 re f").into_bytes()));
                let page = pdf.add_object(dictionary! {
                    "Type" => "Page", "Parent" => Object::Reference(parent),
                    "Contents" => Object::Reference(contents),
                    "Resources" => Dictionary::new(),
                });
                pdf.set_object(parent, dictionary! {
                    "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
                    "MediaBox" => vec![0.into(), 0.into(), 220.into(), 300.into()],
                });
                let catalog = pdf.add_object(dictionary! {
                    "Type" => "Catalog", "Pages" => Object::Reference(parent),
                });
                pdf.trailer.set("Root", Object::Reference(catalog));
                pdf.save(&file).unwrap();
                let score = crate::pdf::Score::open(&engine, &file, index as u32).unwrap();
                let (frame, marks) = score.render_editable(0, width, height).unwrap();
                assert!(marks.is_none());
                annotation_paths.push(store.page_path(&score.source, 0));
                infos.push(ScoreInfo {
                    title: format!("Piece {index}"), source: Some(score.source.clone()), retained: None,
                    first_page: index as u32, count: 1, pdf_start: 0, pdf_count: 1,
                    entry: ScoreEntry::new(file, None),
                });
                frames.push(Arc::new(frame));
            }
        }
        assert_ne!(frames[0].pixels, frames[1].pixels);
        assert_ne!(frames[1].pixels, frames[2].pixels);
        assert_ne!(annotation_paths[0], annotation_paths[1]);
        let (tx, rx) = mpsc::channel();
        let saver = Saver::start(None).unwrap();
        let mut reader = Reader {
            session: 11, concert: true, selected: 0, total: 3,
            visible: Some((key(0), frames[0].clone())), desired: Some(key(0)),
            cache: HashMap::from([(key(0), frames[0].clone())]),
            scores: infos, store: Some(store), saver: Some(saver), responses: Some(rx),
            ..Reader::default()
        };
        reader.ink.bind(Some(annotation_paths[0].clone()), reader.saver.as_ref().unwrap()).unwrap();
        let area = reader.page_area(hwnd).unwrap();
        let start = POINT { x: (area.left + area.right)/2, y: (area.top + area.bottom)/2 };
        assert!(reader.ink.begin(1, area, start, 0.6, Tool::Pen, &reader.settings));
        reader.complete_ink_contact(hwnd);
        reader.prepare_page_surface(screen, &layout);
        let page = reader.page_surface.as_ref().unwrap();
        let outgoing = page.composite.as_ref().unwrap_or(&page.raster).id;

        // Uncached boundary: old raster and its ink remain visible, but cannot
        // be edited as the new selected page. Ignore stale session responses.
        reader.turn(hwnd, 1);
        assert_eq!(reader.selected, 1);
        assert_eq!(reader.desired, Some(key(1)));
        assert_eq!(reader.visible.as_ref().unwrap().0, key(0));
        assert!(reader.editable_frame().is_none());
        assert_eq!(reader.ink.path(), Some(annotation_paths[0].as_path()));
        assert_eq!(reader.ink.layer_version().count, 1);
        assert!(reader.page_animation.is_none() && reader.scene_transition.is_none());
        let stale = PageKey { session: 10, ..key(1) };
        tx.send(Response::Rendered(stale, frames[2].clone())).unwrap();
        reader.receive(hwnd);
        assert_eq!(reader.visible.as_ref().unwrap().0, key(0));

        tx.send(Response::Rendered(key(1), frames[1].clone())).unwrap();
        reader.receive(hwnd);
        assert_eq!(reader.visible.as_ref().unwrap().0, key(1));
        assert!(Arc::ptr_eq(&reader.visible.as_ref().unwrap().1, &frames[1]));
        assert!(reader.scene_transition.is_none());
        let animation = reader.page_animation.as_ref().expect("ordinary forward page turn");
        assert!(animation.forward);
        assert_eq!(animation.outgoing.id, outgoing);
        assert_eq!(reader.ink.path(), Some(annotation_paths[1].as_path()));
        assert_eq!(reader.ink.layer_version().count, 0);
        reader.prepare_page_surface(screen, &layout);

        // Cached backward gesture crosses the same physical file boundary.
        reader.turn_by_gesture(hwnd, -1);
        assert_eq!(reader.visible.as_ref().unwrap().0, key(0));
        assert!(Arc::ptr_eq(&reader.visible.as_ref().unwrap().1, &frames[0]));
        assert!(reader.scene_transition.is_none());
        assert!(!reader.page_animation.as_ref().unwrap().forward);
        assert_eq!(reader.ink.path(), Some(annotation_paths[0].as_path()));
        assert_eq!(reader.ink.layer_version().count, 1);
        reader.prepare_page_surface(screen, &layout);

        // A non-animated jump also holds the current frame while the third PDF
        // arrives, then switches immediately rather than fading to the backdrop.
        reader.cache.remove(&key(2));
        reader.go_to(hwnd, 2);
        assert_eq!(reader.visible.as_ref().unwrap().0, key(0));
        assert!(reader.editable_frame().is_none());
        tx.send(Response::Rendered(key(2), frames[2].clone())).unwrap();
        reader.receive(hwnd);
        assert_eq!(reader.visible.as_ref().unwrap().0, key(2));
        assert!(Arc::ptr_eq(&reader.visible.as_ref().unwrap().1, &frames[2]));
        assert!(reader.scene_transition.is_none() && reader.page_animation.is_none());
        assert_eq!(reader.ink.path(), Some(annotation_paths[2].as_path()));
        assert_eq!(reader.ink.layer_version().count, 0);
        drop(reader);
        assert_ne!(unsafe { ReleaseDC(Some(hwnd), screen) }, 0);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
    #[test]
    fn skips_empty_labels_when_drawing_the_welcome_screen() {
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 120,
            bottom: 40,
        };
        text(dc, bounds, "", TEXT, 16);
        assert!(unsafe { DeleteDC(dc) }.as_bool());
    }

    #[test]
    fn dropped_animation_frame_recovers_without_mouse() {
        let _drawing = canvas::Startup::new().unwrap();
        let hwnd = unsafe { CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), w!("ScoreDraw dropped-frame test"),
            WS_POPUP | WS_VISIBLE, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        // Clear the borrowed test state before destroying the window, including on panic.
        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                unsafe {
                    SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let state = RefCell::new(Reader {
            status: String::from("Synthetic scene"),
            animation: Some(Animation::new(hwnd).unwrap()),
            scene_transition: Some(SceneTransition { started: None }),
            ..Reader::default()
        });
        let _window = TestWindow(hwnd);
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const state) as isize); }
        state.borrow().animate(hwnd);

        let wait_for = |kind, timeout| {
            let deadline = Instant::now() + timeout;
            let mut message = MSG::default();
            while Instant::now() < deadline {
                if unsafe { PeekMessageW(&mut message, Some(hwnd), kind, kind, PM_REMOVE) }.as_bool() {
                    return Some(message);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            None
        };
        let first = wait_for(ANIMATION_FRAME, Duration::from_secs(2)).expect("animation worker posted its first frame");
        {
            // A reentrant message pump may dispatch to the window procedure while
            // Reader is borrowed by a Win32 call; this frame is consumed but not handled.
            let _held = state.borrow_mut();
            unsafe { window_proc(hwnd, first.message, first.wParam, first.lParam); }
        }
        let timer = wait_for(WM_TIMER, Duration::from_secs(1)).expect("a lost frame must have a bounded watchdog");
        assert_eq!(timer.wParam.0, RADIAL_TIMER);
        unsafe { window_proc(hwnd, timer.message, timer.wParam, timer.lParam); }
        // The watchdog must acknowledge the orphaned frame, so the high-resolution
        // worker can resume rather than waiting until pointer input triggers a repaint.
        let resumed = wait_for(ANIMATION_FRAME, Duration::from_secs(1)).expect("animation worker resumes");
        unsafe { window_proc(hwnd, resumed.message, resumed.wParam, resumed.lParam); }
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.borrow().scene_transition.is_some() && Instant::now() < deadline {
            let mut message = MSG::default();
            if unsafe { PeekMessageW(&mut message, Some(hwnd), ANIMATION_FRAME, ANIMATION_FRAME, PM_REMOVE) }.as_bool()
                || unsafe { PeekMessageW(&mut message, Some(hwnd), WM_TIMER, WM_TIMER, PM_REMOVE) }.as_bool()
            {
                unsafe { window_proc(hwnd, message.message, message.wParam, message.lParam); }
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(state.borrow().scene_transition.is_none(), "scene reaches its final painted frame without input");
        if let Some(clock) = &state.borrow().animation { clock.stop(); }
        let _ = unsafe { KillTimer(Some(hwnd), RADIAL_TIMER) };
    }
    #[test]
    fn scene_transition_requires_full_successful_initial_and_final_paints() {
        let _drawing = canvas::Startup::new().unwrap();
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw scene damage test"),
            WS_POPUP, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let layout = Layout::new(hwnd, false);
        let full = layout.viewport;
        let partial = RECT { right: full.right - 1, ..full };
        let mut reader = Reader {
            status: String::from("Synthetic scene"),
            scene_transition: Some(SceneTransition { started: None }),
            ..Reader::default()
        };
        reader.start_presented_animations(hwnd, &layout, partial, false, false);
        assert!(reader.scene_transition.unwrap().started.is_none());
        reader.start_presented_animations(hwnd, &layout, full, true, false);
        assert!(reader.scene_transition.unwrap().started.is_some());
        reader.scene_transition = Some(SceneTransition { started: Some(Instant::now() - SCENE_TRANSITION_TIME) });
        reader.start_presented_animations(hwnd, &layout, partial, false, true);
        assert!(reader.scene_transition.is_some(), "partial hover/toast cannot clear the dissolve");
        reader.start_presented_animations(hwnd, &layout, full, false, true);
        assert!(reader.scene_transition.is_some(), "a bounding box spanning disjoint damage cannot clear the dissolve");
        reader.start_presented_animations(hwnd, &layout, full, true, false);
        assert!(reader.scene_transition.is_some(), "a frame that began dimmed cannot clear the dissolve");
        reader.start_presented_animations(hwnd, &layout, full, true, true);
        assert!(reader.scene_transition.is_none());
        let _ = unsafe { KillTimer(Some(hwnd), RADIAL_TIMER) };
        drop(reader);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
    #[test]
    fn disjoint_damage_does_not_cover_the_viewport() {
        let hwnd = unsafe { CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), w!("ScoreDraw update region test"),
            WS_POPUP | WS_VISIBLE, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let layout = Layout::new(hwnd, false);
        let full = layout.viewport;
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        let left = RECT { right: full.left + 10, ..full };
        let right = RECT { left: full.right - 10, ..full };
        repaint_rect(hwnd, left);
        repaint_rect(hwnd, right);
        let mut bounding = RECT::default();
        assert!(unsafe { GetUpdateRect(hwnd, Some(&mut bounding), false) }.as_bool());
        assert_eq!(bounding, full);
        assert!(!scene_update_covers_viewport(hwnd, full));
        repaint_rect(hwnd, full);
        assert!(scene_update_covers_viewport(hwnd, full));
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn scene_dissolves_without_input_on_open_close_and_reopen() {
        let _drawing = canvas::Startup::new().unwrap();
        for force_gdi in [true, false] {
            let hwnd = unsafe { CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), w!("ScoreDraw scene lifecycle test"),
                WS_POPUP | WS_VISIBLE, 0, 0, 480, 520, None, None, None, None,
            ) }.unwrap();
            let state = RefCell::new(Reader {
                animation: Some(Animation::new(hwnd).unwrap()),
                direct2d_unavailable: force_gdi,
                ..Reader::default()
            });
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const state) as isize); }
            struct TestWindow(HWND);
            impl Drop for TestWindow {
                fn drop(&mut self) {
                    unsafe {
                        SetWindowLongPtrW(self.0, GWLP_USERDATA, 0);
                        let _ = DestroyWindow(self.0);
                    }
                }
            }
            let _window = TestWindow(hwnd);
            let layout = Layout::new(hwnd, false);
            let frame = Arc::new(Frame { width: 240, height: 300, pixels: vec![248; 240 * 300 * 4] });
            for document in [false, true, false, true] {
                {
                    let mut reader = state.borrow_mut();
                    reader.session += 1;
                    reader.total = u32::from(document);
                    reader.selected = 0;
                    reader.visible = if document {
                        Some((PageKey { session: reader.session, index: 0, width: 240, height: 300 }, frame.clone()))
                    } else { None };
                    reader.scene_transition = Some(SceneTransition { started: None });
                    reader.animate(hwnd);
                    repaint_rect(hwnd, layout.viewport);
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                while state.borrow().scene_transition.is_some() && Instant::now() < deadline {
                    let mut message = MSG::default();
                    if unsafe { PeekMessageW(&mut message, Some(hwnd), ANIMATION_FRAME, ANIMATION_FRAME, PM_REMOVE) }.as_bool()
                        || unsafe { PeekMessageW(&mut message, Some(hwnd), WM_TIMER, WM_TIMER, PM_REMOVE) }.as_bool()
                        || unsafe { PeekMessageW(&mut message, Some(hwnd), WM_PAINT, WM_PAINT, PM_REMOVE) }.as_bool()
                    {
                        unsafe { window_proc(hwnd, message.message, message.wParam, message.lParam); }
                    } else {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                let reader = state.borrow();
                assert!(reader.scene_transition.is_none(), "scene did not present: document={document}, force_gdi={force_gdi}");
                if document {
                    eprintln!("scene backend: {}", if reader.direct2d.is_some() { "Direct2D" } else { "GDI" });
                    if force_gdi {
                        let surface = reader.paint_buffer.as_ref().unwrap();
                        let bounds = reader.view.bounds(fit(&frame, layout.viewport), layout.viewport);
                        let x = (bounds.left + bounds.right) / 2;
                        let y = (bounds.top + bounds.bottom) / 2;
                        let pixel = unsafe { GetPixel(surface.dc, x, y) }.0;
                        assert_eq!(pixel & 0x00ff_ffff, 0x00f8_f8f8, "undimmed page pixel");
                    }
                }
            }
            if let Some(clock) = &state.borrow().animation { clock.stop(); }
            let _ = unsafe { KillTimer(Some(hwnd), RADIAL_TIMER) };
        }
    }
    #[test]
    fn scene_transition_finishes_without_a_minimum_wait_for_the_content() {
        let waiting = SceneTransition { started: None };
        assert_eq!(waiting.opacity(), 235);
        assert_eq!(SceneTransition::opacity_at(0.5), 118);
        assert!(SceneTransition::opacity_at(0.25) > SceneTransition::opacity_at(0.75));
        let elapsed = SceneTransition { started: Some(Instant::now() - SCENE_TRANSITION_TIME) };
        assert_eq!(elapsed.opacity(), 0);
        let key = PageKey { session: 8, index: 4, width: 800, height: 900 };
        assert!(starts_new_scene(None, key));
        assert!(starts_new_scene(Some((7, 4)), key));
        assert!(!starts_new_scene(Some((8, 4)), key));
        assert!(!starts_new_scene(Some((8, 3)), key));
    }

    #[test]
    fn splash_art_fits_landscape_and_portrait_without_stretching() {
        let _drawing = canvas::Startup::new().unwrap();
        assert!(canvas::Bitmap::from_png(SPLASH_ART).is_some());
        for (width, height) in [(1600, 900), (800, 1280), (600, 220), (1, 1)] {
            let v = RECT { left: 10, top: 40, right: 10 + width, bottom: 40 + height };
            let r = splash_bounds(v, 800);
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            assert!(r.left >= v.left && r.right <= v.right);
            assert!(r.top >= v.top && r.bottom <= v.bottom);
            assert!(w <= 800 && h == w * 19 / 40);
            assert!((r.left - v.left - (v.right - r.right)).abs() <= 1);
            assert!((r.top - v.top - (v.bottom - r.bottom)).abs() <= 1);
        }
    }

    #[test]
    fn welcome_logo_keeps_smooth_edges_at_display_scales() {
        let _drawing = canvas::Startup::new().unwrap();
        let reader = Reader {
            welcome_logo: Some(canvas::Bitmap::from_png(WELCOME_LOGO).unwrap()),
            ..Reader::default()
        };
        let screen = unsafe { GetDC(None) };
        assert!(!screen.is_invalid());
        for scale in [1.0, 1.5, 2.0, 3.0] {
            let client = RECT {
                right: (420.0 * scale) as i32,
                bottom: (485.0 * scale) as i32,
                ..RECT::default()
            };
            let layout = Layout {
                client,
                viewport: client,
                strip: None,
                scale,
                dpi: scale,
            };
            let surface = Surface::new(screen, client.right, client.bottom).unwrap();
            reader.draw(HWND::default(), surface.dc, &layout, client);

            let logo = browse::home_logo(&layout);
            let center = (logo.left + logo.right) / 2;
            let top = logo.top;
            let pixel = |y| unsafe { GetPixel(surface.dc, center, top + y) };
            assert_eq!(pixel(0), BACKGROUND);
            let logo_fill = COLORREF(0x87_C9_B7); // #B7C987 in Win32 BGR order.
            assert_eq!(pixel(layout.px(19)), logo_fill);
            assert!((1..layout.px(19)).any(|y| {
                let color = pixel(y);
                color != BACKGROUND && color != logo_fill
            }));
        }
        assert_ne!(unsafe { ReleaseDC(None, screen) }, 0);
    }

    #[test]
    fn compact_audio_cards_keep_the_primary_control_and_can_expand() {
        let viewport = RECT {
            right: 960,
            bottom: 720,
            ..RECT::default()
        };
        let layout = Layout {
            client: viewport,
            viewport,
            strip: None,
            scale: 1.0,
            dpi: 1.0,
        };
        let mut reader = Reader::default();
        for slot in [0, 1] {
            reader.overlay.toggle_audio(slot);
            reader.overlay.advance_audio(0.2);
            let expanded = reader
                .cards(&layout)
                .into_iter()
                .find(|card| card.floating == Some(slot))
                .unwrap();
            if slot == 0 {
                assert!(
                    expanded.buttons.iter().any(|button| button.event == Event::TapTempo)
                );
            }
            reader.overlay.toggle_compact(slot);
            reader.overlay.advance_audio(0.09);
            let midway = reader.cards(&layout).into_iter()
                .find(|card| card.floating == Some(slot)).unwrap();
            assert!(midway.rect.bottom - midway.rect.top > 78);
            assert!(midway.rect.bottom - midway.rect.top < expanded.rect.bottom - expanded.rect.top);
            assert!(midway.opacity < 1.0);
            assert!(!midway.interactive);
            reader.overlay.advance_audio(0.12);
            let compact = reader
                .cards(&layout)
                .into_iter()
                .find(|card| card.floating == Some(slot))
                .unwrap();
            assert!(
                compact.rect.bottom - compact.rect.top < expanded.rect.bottom - expanded.rect.top
            );
            for event in [
                Event::AudioCompact(slot),
                Event::AudioToggle(slot),
                Event::AudioClose(slot),
            ] {
                let control = compact.buttons.iter().find(|button| button.event == event).unwrap();
                let hit = POINT {
                    x: (control.rect.left + control.rect.right) / 2,
                    y: (control.rect.top + control.rect.bottom) / 2,
                };
                assert_eq!(compact.grab(0, hit).event, Some(event));
            }
            reader.overlay.close_audio(slot);
            assert!(!reader.overlay.audio_visible());
            reader.overlay.advance_audio(0.2);
        }
    }

    #[test]
    fn concert_controls_jump_to_the_first_playable_page_of_each_neighbor() {
        let scratch = crate::data::Scratch::new();
        let path = scratch.0.join("score.pdf");
        std::fs::write(&path, b"sample").unwrap();
        let (source, _) = ScoreFile::open(&path).unwrap();
        let score = |first_page, count, pdf_start| ScoreInfo {
            retained: None,
            title: String::new(),
            source: Some(source.clone()),
            first_page,
            count,
            pdf_start,
            pdf_count: 20,
            entry: ScoreEntry::Whole(path.clone()),
        };
        let mut reader = Reader {
            concert: true,
            selected: 2,
            scores: vec![score(0, 4, 6), score(4, 3, 10)],
            ..Reader::default()
        };
        assert_eq!(reader.score_destination(-1), None);
        assert_eq!(reader.score_destination(1), Some(4));
        reader.selected = 6;
        assert_eq!(reader.score_destination(-1), Some(0));
        assert_eq!(reader.score_destination(1), None);
    }

    #[test]
    fn rounded_buttons_and_circles_blend_their_edges() {
        let _graphics = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let surface = Surface::new(screen, 90, 50).unwrap();
        let bounds = RECT { right: 90, bottom: 50, ..RECT::default() };
        fill(surface.dc, bounds, BACKGROUND);
        let button = RECT { left: 4, top: 4, right: 43, bottom: 42 };
        let disc = offset(button, 43, 0);
        rounded(surface.dc, button, ACCENT, 24);
        circle(surface.dc, disc, ACCENT, ACCENT, 0.0);
        for bounds in [button, disc] {
            assert!((bounds.top..bounds.top + 10).any(|y| {
                (bounds.left..bounds.left + 15).any(|x| {
                    let pixel = unsafe { GetPixel(surface.dc, x, y) };
                    pixel != BACKGROUND && pixel != ACCENT
                })
            }));
        }
        drop(surface);
        let _ = unsafe { ReleaseDC(None, screen) };
    }

    #[test]
    fn closing_a_document_returns_to_start_and_preserves_history() {
        let mut reader = Reader {
            total: 3,
            selected: 2,
            recent: vec![ReadingPosition { path: PathBuf::from("score.pdf"), page: 2 }],
            ..Reader::default()
        };
        reader.overlay.open(Sheet::Preferences);
        reader.overlay.tick();
        reader.close_document(HWND::default());
        assert_eq!(reader.total, 0);
        assert_eq!(reader.selected, 0);
        assert!(reader.status.is_empty());
        assert!(!reader.overlay.drawer);
        assert_eq!(reader.overlay.sheet, None);
        assert_eq!(reader.recent.len(), 1);
        assert_eq!(reader.recent[0].page, 2);
    }

    #[test]
    fn only_the_currently_selected_page_is_editable() {
        let key = PageKey {
            session: 3,
            index: 6,
            width: 3,
            height: 3,
        };
        let frame = Arc::new(Frame {
            width: 3,
            height: 3,
            pixels: vec![0; 36],
        });
        let mut reader = Reader {
            session: key.session,
            selected: key.index,
            visible: Some((key, frame)),
            ..Reader::default()
        };
        assert!(reader.editable_frame().is_some());
        reader.selected = key.index + 1;
        assert!(reader.editable_frame().is_none());
        reader.selected = key.index;
        reader.session = key.session + 1;
        assert!(reader.editable_frame().is_none());
    }
}
