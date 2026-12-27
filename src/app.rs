//! 窗口、托盘和快捷键。
//!
//! 很多 Win32 调用会当场再触发窗口消息，所以先在借用里改状态，
//! 需要调用它们的事记成 `Then`，等借用释放后再做。
use crate::model::{Provider, PROVIDERS};
use crate::settings::{self, Hotkey, Look, Settings};
use crate::view::{self, Action, Kit, Page, Scene, Spot};
use crate::{clock, codex, icon, model, refresh};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, Result, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("CreditMonitorWindow");
const WM_TRAY: u32 = WM_APP + 1;
const WM_SUMMON: u32 = WM_APP + 2;
const WM_REFRESHED: u32 = WM_APP + 3;
const HOTKEY: i32 = 1;
const TIMER_DATA: usize = 1;
const TIMER_FRAME: usize = 2;
const MENU_OPEN: usize = 1;
const MENU_SETTINGS: usize = 2;
const MENU_QUIT: usize = 3;

/// 读取线程放结果的地方
type Inbox = Arc<Mutex<Vec<(Provider, std::result::Result<(), String>)>>>;

struct App {
    hwnd: HWND,
    root: PathBuf,
    data: PathBuf,
    codex: codex::Reader,
    kit: Kit,
    target: Option<ID2D1HwndRenderTarget>,
    rows: Vec<model::Row>,
    settings: Settings,
    autostart: bool,
    page: Page,
    recording: bool,
    notice: Option<String>,
    hover: Option<Spot>,
    focus: Option<Action>,
    opened: Instant,
    /// 点托盘时窗口会先失去焦点，记下时刻才知道点之前它是不是在最前面
    blurred: Option<Instant>,
    tray: Option<HICON>,
    restarted: u32,
    inbox: Inbox,
    /// 还没读完的几家
    reading: Vec<Provider>,
    read_at: Option<Instant>,
    trouble: Option<String>,
}

/// 释放借用后再做的事
enum Then {
    Nothing,
    Show,
    Hide,
    Fit,
    Pin,
    Drag,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|app| app.try_borrow_mut().ok()?.as_mut().map(f))
}

pub fn run(root: PathBuf, visible: bool) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _mutex = CreateMutexW(None, false, w!("CreditMonitorSingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(other) = FindWindowW(CLASS, None) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(other), WM_SUMMON, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        }
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as _))?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        // 带边框样式才有系统阴影和圆角，边框本身在 WM_NCCALCSIZE 里去掉
        let style = WS_POPUP | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(WS_EX_APPWINDOW, CLASS, w!("额度"), style, 0, 0, 0, 0, None, None, Some(instance), None)?;
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corner).cast(), 4);

        let data = root.join("data");
        let codex_home = std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| std::env::home_dir().map(|h| h.join(".codex")));
        let mut app = App {
            hwnd,
            root,
            codex: codex::Reader::new(codex_home.unwrap_or_default()),
            kit: Kit::new()?,
            target: None,
            rows: Vec::new(),
            settings: Settings::load(&data),
            data,
            autostart: settings::autostart(),
            page: Page::Limits,
            recording: false,
            notice: None,
            hover: None,
            focus: None,
            opened: Instant::now(),
            blurred: None,
            tray: None,
            restarted: RegisterWindowMessageW(w!("TaskbarCreated")),
            inbox: Inbox::default(),
            reading: Vec::new(),
            read_at: None,
            trouble: None,
        };
        app.reload();
        let taken = !app.bind();
        app.paint_border();
        APP.with(|slot| *slot.borrow_mut() = Some(app));
        SetTimer(Some(hwnd), TIMER_DATA, 60_000, None);
        if visible || taken {
            apply(hwnd, Then::Show);
        } else {
            trim();
        }

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        Ok(())
    }
}

/// 收起后把暂时不用的内存还给系统
fn trim() {
    let _ = unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

impl App {
    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn scale(&self) -> f32 {
        // 账号多到放不下时窗口会整体缩小，所以按实际宽度算
        let mut area = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut area) };
        area.right.max(1) as f32 / view::WIDTH
    }

    fn is_dark(&self) -> bool {
        match self.settings.look {
            Look::Auto => settings::system_is_dark(),
            Look::Light => false,
            Look::Dark => true,
        }
    }

    fn paint_border(&self) {
        let color = view::border(self.is_dark());
        let _ = unsafe { DwmSetWindowAttribute(self.hwnd, DWMWA_BORDER_COLOR, (&raw const color).cast(), 4) };
    }

    fn height(&self) -> f32 {
        view::height(&self.rows, self.settings.showing())
    }

    /// 换了内容，刻度重新展开一次
    fn replay(&mut self) {
        self.opened = Instant::now();
        unsafe { SetTimer(Some(self.hwnd), TIMER_FRAME, USER_TIMER_MINIMUM, None) };
    }

    /// 重读本地记录。返回窗口高度是否要变。
    fn reload(&mut self) -> bool {
        let rows = model::load(&self.data, &mut self.codex, clock::now());
        let is_resized = view::height(&rows, self.settings.showing()) != self.height();
        self.rows = rows;
        self.update_tray();
        is_resized
    }

    /// 主动读一次额度。呼出窗口时隔得够久才读，点按钮时马上读。
    fn refresh(&mut self, is_asked: bool) {
        let gap = Duration::from_secs(self.settings.refresh_minutes as u64 * 60);
        let is_due = !gap.is_zero() && self.read_at.is_none_or(|t| t.elapsed() >= gap);
        if !self.reading.is_empty() || !(is_asked || is_due) {
            return;
        }
        let (inbox, hwnd) = (self.inbox.clone(), self.hwnd.0 as isize);
        self.reading = refresh::start(&self.root, move |provider, result| {
            if let Ok(mut inbox) = inbox.lock() {
                inbox.push((provider, result));
            }
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_REFRESHED, WPARAM(0), LPARAM(0)) };
        });
        self.read_at = Some(Instant::now());
        self.trouble = self.reading.is_empty().then(|| "还没有接入任何一家，读不到额度".into());
        unsafe { SetTimer(Some(self.hwnd), TIMER_FRAME, USER_TIMER_MINIMUM, None) };
        self.redraw();
    }

    fn receive(&mut self) {
        let results = self.inbox.lock().map(|mut inbox| std::mem::take(&mut *inbox)).unwrap_or_default();
        for (provider, result) in results {
            self.reading.retain(|p| *p != provider);
            if let Err(message) = result {
                let line = format!("{} 没读到：{message}", provider.name());
                self.trouble = Some(self.trouble.take().map_or(line.clone(), |before| format!("{before}；{line}")));
            }
        }
    }

    fn update_tray(&mut self) {
        let tightest = model::tightest(&self.rows);
        let (left, hue) = tightest.map_or((0.0, [138.0, 163.0, 166.0]), |(r, _, left)| (left, view::icon_hue(self.rows[r].provider, left)));
        let (headline, below) = view::headline(&self.rows, clock::now());
        unsafe {
            let size = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()).max(16);
            let pixels = icon::pixels(size as usize, left, hue);
            let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
            let Ok(image) = CreateIcon(None, size, size, 1, 32, mask.as_ptr(), pixels.as_ptr()) else { return };
            let mut entry = self.tray_entry();
            entry.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            entry.uCallbackMessage = WM_TRAY;
            entry.hIcon = image;
            let tip: Vec<u16> = format!("{headline}\n{below}").encode_utf16().take(127).collect();
            entry.szTip[..tip.len()].copy_from_slice(&tip);
            // 资源管理器重启后图标会消失，改不动就重新加
            if !Shell_NotifyIconW(NIM_MODIFY, &entry).as_bool() {
                let _ = Shell_NotifyIconW(NIM_ADD, &entry);
            }
            if let Some(old) = self.tray.replace(image) {
                let _ = DestroyIcon(old);
            }
        }
    }

    fn tray_entry(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: 1, ..Default::default() }
    }

    fn bind(&mut self) -> bool {
        let Hotkey { mods, key } = self.settings.hotkey;
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY);
            let is_bound = RegisterHotKey(Some(self.hwnd), HOTKEY, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, key).is_ok();
            self.notice = (!is_bound).then(|| format!("{} 被其他程序占用了，点这里换一个", self.settings.hotkey.names().join("+")));
            is_bound
        }
    }

    fn stop_recording(&mut self) {
        if std::mem::take(&mut self.recording) {
            self.bind();
        }
    }

    fn record(&mut self, key: VIRTUAL_KEY) {
        if matches!(key, VK_CONTROL | VK_MENU | VK_SHIFT | VK_LWIN | VK_RWIN | VK_PROCESSKEY) {
            return;
        }
        let held = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        let mut mods = 0;
        for (is_held, flag) in [(held(VK_CONTROL), MOD_CONTROL), (held(VK_MENU), MOD_ALT), (held(VK_SHIFT), MOD_SHIFT), (held(VK_LWIN) || held(VK_RWIN), MOD_WIN)] {
            if is_held {
                mods |= flag.0;
            }
        }
        if key == VK_ESCAPE && mods == 0 {
            return self.stop_recording();
        }
        let chosen = Hotkey { mods, key: key.0 as u32 };
        if !chosen.is_usable() {
            self.notice = Some("要带上 Ctrl、Alt 或 Win，否则会影响正常打字".into());
            return;
        }
        let before = std::mem::replace(&mut self.settings.hotkey, chosen);
        self.recording = false;
        if self.bind() {
            self.settings.save(&self.data);
        } else {
            let notice = format!("{} 被其他程序占用了，换一个试试", chosen.names().join("+"));
            self.settings.hotkey = before;
            self.bind();
            self.notice = Some(notice);
        }
    }

    fn act(&mut self, action: Action) -> Then {
        if action != Action::Hotkey {
            self.stop_recording();
        }
        match action {
            Action::Settings | Action::Back => {
                self.page = if action == Action::Settings { Page::Settings } else { Page::Limits };
                self.hover = None;
                self.focus = None;
            }
            Action::Hide => return Then::Hide,
            Action::View => {
                self.settings.split = !self.settings.split;
                self.settings.save(&self.data);
                self.replay();
                self.redraw();
                return Then::Fit;
            }
            Action::Refresh => self.refresh(true),
            Action::Interval => {
                self.settings.refresh_minutes = match self.settings.refresh_minutes {
                    0 => 5,
                    1..15 => 15,
                    15..60 => 60,
                    _ => 0,
                };
                self.settings.save(&self.data);
            }
            Action::Tab(provider) => {
                if provider != self.settings.provider {
                    self.settings.provider = provider;
                    self.settings.save(&self.data);
                    self.replay();
                }
            }
            Action::Hotkey => {
                self.recording = !self.recording;
                self.notice = None;
                if self.recording {
                    // 先松开旧的，否则按它会直接收起窗口
                    let _ = unsafe { UnregisterHotKey(Some(self.hwnd), HOTKEY) };
                } else {
                    self.bind();
                }
            }
            Action::Look => {
                self.settings.look = match self.settings.look {
                    Look::Auto => Look::Light,
                    Look::Light => Look::Dark,
                    Look::Dark => Look::Auto,
                };
                self.settings.save(&self.data);
                self.paint_border();
            }
            Action::Pin => {
                self.settings.pinned = !self.settings.pinned;
                self.settings.save(&self.data);
                self.redraw();
                return Then::Pin;
            }
            Action::Autostart => {
                settings::set_autostart(!self.autostart);
                self.autostart = settings::autostart();
            }
        }
        self.redraw();
        Then::Nothing
    }

    fn key(&mut self, key: VIRTUAL_KEY) -> Then {
        if self.recording {
            self.record(key);
            self.redraw();
            return Then::Nothing;
        }
        match key {
            VK_ESCAPE if self.page == Page::Settings => return self.act(Action::Back),
            VK_ESCAPE => return Then::Hide,
            VK_F5 if self.page == Page::Limits => return self.act(Action::Refresh),
            VK_LEFT | VK_RIGHT if self.page == Page::Limits && self.settings.split => {
                let step = if key == VK_LEFT { PROVIDERS.len() - 1 } else { 1 };
                let next = PROVIDERS[(self.settings.provider as usize + step) % PROVIDERS.len()];
                self.focus = None;
                return self.act(Action::Tab(next));
            }
            VK_TAB => {
                let all = view::actions(self.page, self.settings.showing(), self.height());
                let at = all.iter().position(|(a, _)| Some(*a) == self.focus);
                let is_back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let next = match (at, is_back) {
                    (None, false) => 0,
                    (None, true) => all.len() - 1,
                    (Some(i), false) => (i + 1) % all.len(),
                    (Some(i), true) => (i + all.len() - 1) % all.len(),
                };
                self.focus = Some(all[next].0);
                self.redraw();
            }
            VK_RETURN | VK_SPACE => {
                if let Some(action) = self.focus {
                    return self.act(action);
                }
            }
            _ => {}
        }
        Then::Nothing
    }

    fn spot(&self, at: LPARAM) -> Option<Spot> {
        let scale = self.scale();
        let (x, y) = (at.0 as i16 as f32 / scale, (at.0 >> 16) as i16 as f32 / scale);
        view::hit(self.page, &self.rows, self.settings.showing(), x, y)
    }

    fn elapsed(&self) -> f32 {
        let mut is_animated = BOOL(1);
        let _ = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut is_animated).cast()), Default::default()) };
        if is_animated.as_bool() { self.opened.elapsed().as_secs_f32() } else { f32::MAX }
    }

    fn paint(&mut self) -> Result<()> {
        if self.target.is_none() {
            let mut area = RECT::default();
            unsafe { GetClientRect(self.hwnd, &mut area)? };
            let size = D2D_SIZE_U { width: area.right as u32, height: area.bottom as u32 };
            self.target = Some(self.kit.target(self.hwnd, size, self.scale() * 96.0)?);
        }
        let elapsed = self.elapsed();
        if elapsed > view::sweep_seconds(self.rows.len()) && (self.reading.is_empty() || elapsed == f32::MAX) {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_FRAME) };
        }
        let scene = Scene {
            page: self.page,
            rows: &self.rows,
            settings: &self.settings,
            autostart: self.autostart,
            recording: self.recording,
            notice: self.notice.as_deref(),
            reading: &self.reading,
            spin: self.read_at.filter(|_| elapsed < f32::MAX).map_or(0.0, |t| t.elapsed().as_secs_f32()),
            read_ago: self.read_at.map(|t| t.elapsed().as_secs() as i64),
            trouble: self.trouble.as_deref(),
            hover: self.hover,
            focus: self.focus,
            now: clock::now(),
            elapsed,
            dark: self.is_dark(),
        };
        let drawn = self.target.as_ref().map_or(Ok(()), |target| self.kit.draw(target, &scene));
        if drawn.is_err() {
            // 绘制环境失效时丢掉，下次重建
            self.target = None;
        }
        drawn
    }
}

/// 窗口该在的位置：上次放的地方；没放过或屏幕变了就贴着托盘那一角。
fn place(hwnd: HWND, saved: Option<(i32, i32)>, height: f32) -> RECT {
    unsafe {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let monitor = match saved {
            Some((x, y)) => MonitorFromPoint(POINT { x: x + 40, y: y + 40 }, MONITOR_DEFAULTTONULL),
            None => HMONITOR::default(),
        };
        let is_saved = !monitor.is_invalid();
        let monitor = if is_saved { monitor } else { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut _dpi_y) = (96, 96);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut _dpi_y).is_err() {
            dpi = GetDpiForWindow(hwnd);
        }
        let room = (info.rcWork.bottom - info.rcWork.top) as f32 / (height + 32.0);
        let scale = (dpi as f32 / 96.0).min(room);
        let (w, h) = ((view::WIDTH * scale).round() as i32, (height * scale).round() as i32);
        let (work, gap) = (info.rcWork, (16.0 * scale) as i32);
        let (x, y) = if is_saved { saved.unwrap_or_default() } else { (work.right - w - gap, work.bottom - h - gap) };
        let x = x.min(work.right - w).max(work.left);
        let y = y.min(work.bottom - h).max(work.top);
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }
}

fn apply(hwnd: HWND, then: Then) {
    unsafe {
        match then {
            Then::Nothing => {}
            Then::Show => {
                let Some((saved, height, is_pinned)) = with(|a| {
                    if !IsWindowVisible(a.hwnd).as_bool() {
                        a.reload();
                        a.autostart = settings::autostart();
                        a.opened = Instant::now();
                        a.refresh(false);
                    }
                    (a.settings.position, a.height(), a.settings.pinned)
                }) else {
                    return;
                };
                let to = place(hwnd, saved, height);
                let above = if is_pinned { HWND_TOPMOST } else { HWND_NOTOPMOST };
                let _ = SetWindowPos(hwnd, Some(above), to.left, to.top, to.right - to.left, to.bottom - to.top, SWP_FRAMECHANGED | SWP_NOACTIVATE);
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(hwnd);
                SetTimer(Some(hwnd), TIMER_DATA, 5_000, None);
                SetTimer(Some(hwnd), TIMER_FRAME, USER_TIMER_MINIMUM, None);
            }
            Then::Hide => {
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = KillTimer(Some(hwnd), TIMER_FRAME);
                SetTimer(Some(hwnd), TIMER_DATA, 60_000, None);
                with(|a| {
                    a.stop_recording();
                    a.target = None;
                    a.page = Page::Limits;
                    a.hover = None;
                    a.focus = None;
                    a.trouble = None;
                });
                trim();
            }
            Then::Fit => {
                // 从原来放的地方重新算，变高时挪开的位置变矮后能还原
                let Some((saved, height)) = with(|a| (a.settings.position, a.height())) else { return };
                let to = place(hwnd, saved, height);
                let _ = SetWindowPos(hwnd, None, to.left, to.top, to.right - to.left, to.bottom - to.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            Then::Pin => {
                let is_pinned = with(|a| a.settings.pinned).unwrap_or_default();
                let above = if is_pinned { HWND_TOPMOST } else { HWND_NOTOPMOST };
                let _ = SetWindowPos(hwnd, Some(above), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            Then::Drag => {
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
            }
        }
    }
}

fn toggle(hwnd: HWND) {
    let is_front = with(|a| unsafe {
        IsWindowVisible(hwnd).as_bool() && (GetForegroundWindow() == hwnd || a.blurred.is_some_and(|t| t.elapsed() < Duration::from_millis(300)))
    });
    apply(hwnd, if is_front.unwrap_or_default() { Then::Hide } else { Then::Show });
}

fn menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let keys = with(|a| a.settings.hotkey.names().join("+")).unwrap_or_default();
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, &HSTRING::from(format!("打开看板\t{keys}")));
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("设置"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("退出"));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // 不先到前台的话，点别处菜单不会关
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        match picked.0 as usize {
            MENU_OPEN => apply(hwnd, Then::Show),
            MENU_SETTINGS => {
                with(|a| a.act(Action::Settings));
                apply(hwnd, Then::Show);
            }
            MENU_QUIT => drop(DestroyWindow(hwnd)),
            _ => {}
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let done = LRESULT(0);
    unsafe {
        match message {
            WM_NCCALCSIZE if wp.0 != 0 => return done,
            // 有边框样式，但不给拖边改大小
            WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
            WM_NCACTIVATE => return LRESULT(1),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                with(|a| a.paint());
                let _ = ValidateRect(Some(hwnd), None);
                return done;
            }
            WM_TIMER | WM_REFRESHED => {
                let is_news = message == WM_REFRESHED || wp.0 == TIMER_DATA;
                let is_resized = with(|a| {
                    a.receive();
                    let is_resized = is_news && a.reload();
                    a.redraw();
                    is_resized
                });
                let is_shown = IsWindowVisible(hwnd).as_bool();
                if is_resized == Some(true) && is_shown {
                    apply(hwnd, Then::Fit);
                }
                if is_news && !is_shown {
                    trim();
                }
                return done;
            }
            WM_SIZE => {
                with(|a| a.target = None);
                return done;
            }
            WM_DPICHANGED => {
                let to = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, to.left, to.top, to.right - to.left, to.bottom - to.top, SWP_NOZORDER | SWP_NOACTIVATE);
                with(|a| a.target = None);
                return done;
            }
            WM_EXITSIZEMOVE => {
                let mut at = RECT::default();
                let _ = GetWindowRect(hwnd, &mut at);
                with(|a| {
                    a.settings.position = Some((at.left, at.top));
                    a.settings.save(&a.data);
                });
                return done;
            }
            WM_SETTINGCHANGE => {
                with(|a| {
                    a.paint_border();
                    a.redraw();
                });
            }
            WM_ACTIVATE => {
                let is_active = wp.0 & 0xFFFF != 0;
                with(|a| {
                    a.blurred = (!is_active).then(Instant::now);
                    if !is_active {
                        a.stop_recording();
                        a.redraw();
                    }
                });
            }
            WM_MOUSEMOVE => {
                let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut track);
                with(|a| {
                    let spot = a.spot(lp);
                    if spot != a.hover {
                        a.hover = spot;
                        a.redraw();
                    }
                });
                return done;
            }
            WM_MOUSELEAVE => {
                with(|a| {
                    a.hover = None;
                    a.redraw();
                });
                return done;
            }
            WM_LBUTTONDOWN => {
                let then = with(|a| {
                    a.focus = None;
                    match a.spot(lp) {
                        Some(Spot::Action(action)) => a.act(action),
                        _ => Then::Drag,
                    }
                });
                apply(hwnd, then.unwrap_or(Then::Nothing));
                return done;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let is_recording = with(|a| a.recording).unwrap_or_default();
                if message == WM_KEYDOWN || is_recording {
                    let then = with(|a| a.key(VIRTUAL_KEY(wp.0 as u16)));
                    apply(hwnd, then.unwrap_or(Then::Nothing));
                    return done;
                }
            }
            // 录快捷键时按 Alt 组合会响系统提示音
            WM_SYSCHAR => return done,
            WM_HOTKEY => {
                toggle(hwnd);
                return done;
            }
            WM_SUMMON => {
                apply(hwnd, Then::Show);
                return done;
            }
            WM_TRAY => {
                match lp.0 as u32 & 0xFFFF {
                    WM_LBUTTONUP => toggle(hwnd),
                    WM_RBUTTONUP => menu(hwnd),
                    _ => {}
                }
                return done;
            }
            WM_SYSCOMMAND if wp.0 as u32 & 0xFFF0 == SC_MINIMIZE => {
                apply(hwnd, Then::Hide);
                return done;
            }
            WM_CLOSE => {
                apply(hwnd, Then::Hide);
                return done;
            }
            WM_DESTROY => {
                with(|a| {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &a.tray_entry());
                });
                PostQuitMessage(0);
                return done;
            }
            _ => {
                if with(|a| message == a.restarted).unwrap_or_default() {
                    with(|a| a.update_tray());
                    return done;
                }
            }
        }
        DefWindowProcW(hwnd, message, wp, lp)
    }
}
