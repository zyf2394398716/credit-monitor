//! 画面：版式、配色和绘制。所有尺寸都是 96 DPI 下的单位。
use crate::clock;
use crate::model::{self, Limit, Provider, Row, State, PROVIDERS};
use crate::settings::{Look, Settings};
use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

pub const WIDTH: f32 = 836.0;
const PAD: f32 = 28.0;
const FOOT: f32 = 50.0;
/// 三家各占一列
const GAP: f32 = 36.0;
const COLUMN: f32 = (WIDTH - PAD * 2.0 - GAP * 2.0) / 3.0;
/// 列标题下面那条线
const TOP: f32 = 136.0;
/// 每列里再分左右两格：5 小时、每周
const CELL: f32 = 110.0;
const CELL_X: [f32; 2] = [0.0, COLUMN - CELL];
const CELL_H: f32 = 80.0;
const TITLE_H: f32 = 34.0;
const GROUP_H: f32 = 20.0;
const ACCOUNT_GAP: f32 = 16.0;
/// 一根刻度代表 5%
const TICKS: usize = 20;
const STEP: f32 = CELL / TICKS as f32;

/// 每行依次展开，单行 460 毫秒
const SWEEP: f32 = 0.46;
const STAGGER: f32 = 0.045;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Settings,
    Back,
    Hide,
    Hotkey,
    Look,
    Pin,
    Autostart,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Spot {
    Action(Action),
    Cell(usize, usize),
}

#[derive(Clone, Copy)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> Area {
        Area { x, y, w, h }
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }

    fn rect(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Limits,
    Settings,
}

/// 画一帧需要的全部信息
pub struct Scene<'a> {
    pub page: Page,
    pub rows: &'a [Row],
    pub settings: &'a Settings,
    pub autostart: bool,
    pub recording: bool,
    pub notice: Option<&'a str>,
    pub hover: Option<Spot>,
    pub focus: Option<Action>,
    pub now: i64,
    /// 打开后过了多少秒；不播动画时给一个大数
    pub elapsed: f32,
    pub dark: bool,
}

/// 一行记录（一个账号的一组额度）在画面里的位置
struct Slot {
    x: f32,
    top: f32,
    cells: f32,
    /// 是否要写账号名；同一账号的第二组不再写
    is_new: bool,
}

/// 每家一列，账号从上往下排
fn arrange(rows: &[Row]) -> Vec<Slot> {
    let mut ends = [TOP; PROVIDERS.len()];
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let column = row.provider as usize;
            let is_new = i == 0 || (rows[i - 1].provider, &rows[i - 1].title) != (row.provider, &row.title);
            let is_first = ends[column] == TOP;
            let top = ends[column] + if is_new && !is_first { ACCOUNT_GAP } else { 0.0 };
            let cells = top + if is_new { TITLE_H } else { 10.0 } + if row.group.is_empty() { 0.0 } else { GROUP_H };
            ends[column] = cells + CELL_H;
            Slot { x: PAD + column as f32 * (COLUMN + GAP), top, cells, is_new }
        })
        .collect()
}

pub fn height(rows: &[Row]) -> f32 {
    let lowest = arrange(rows).iter().map(|slot| slot.cells + CELL_H).fold(0.0, f32::max);
    // 设置页也要放得下
    (lowest + 14.0 + FOOT).max(430.0)
}

pub fn sweep_seconds(rows: usize) -> f32 {
    SWEEP + STAGGER * rows as f32
}

const BUTTONS: [Area; 2] = [Area::new(WIDTH - 88.0, 20.0, 34.0, 34.0), Area::new(WIDTH - 50.0, 20.0, 34.0, 34.0)];

const OPTIONS: [(Action, &str, &str); 4] = [
    (Action::Hotkey, "呼出和收起", "在任何程序里按下就出现，再按一次收回托盘"),
    (Action::Look, "外观", "跟随系统，或者固定一种"),
    (Action::Pin, "窗口置顶", "让看板一直浮在其他窗口上面"),
    (Action::Autostart, "开机启动", "登录 Windows 后安静地待在托盘里"),
];

fn option_area(i: usize) -> Area {
    Area::new(PAD - 12.0, 96.0 + i as f32 * 78.0, WIDTH - PAD * 2.0 + 24.0, 70.0)
}

pub fn actions(page: Page) -> Vec<(Action, Area)> {
    match page {
        Page::Limits => vec![(Action::Settings, BUTTONS[0]), (Action::Hide, BUTTONS[1])],
        Page::Settings => {
            let mut out: Vec<_> = OPTIONS.iter().enumerate().map(|(i, o)| (o.0, option_area(i))).collect();
            out.extend([(Action::Back, BUTTONS[0]), (Action::Hide, BUTTONS[1])]);
            out
        }
    }
}

pub fn hit(page: Page, rows: &[Row], x: f32, y: f32) -> Option<Spot> {
    if let Some((action, _)) = actions(page).into_iter().find(|(_, area)| area.contains(x, y)) {
        return Some(Spot::Action(action));
    }
    if page == Page::Settings {
        return None;
    }
    let slots = arrange(rows);
    (0..rows.len())
        .flat_map(|r| (0..2).map(move |c| (r, c)))
        .find(|&(r, c)| Area::new(slots[r].x + CELL_X[c], slots[r].cells, CELL, CELL_H).contains(x, y))
        .map(|(r, c)| Spot::Cell(r, c))
}

type Color = D2D1_COLOR_F;

const fn rgb(hex: u32) -> Color {
    Color { r: (hex >> 16 & 0xFF) as f32 / 255.0, g: (hex >> 8 & 0xFF) as f32 / 255.0, b: (hex & 0xFF) as f32 / 255.0, a: 1.0 }
}

const fn fade(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

struct Palette {
    top: Color,
    bottom: Color,
    text: Color,
    muted: Color,
    line: Color,
    alert: Color,
    /// 依次是 Claude、OpenAI、Google
    hues: [Color; 3],
}

const DARK: Palette = Palette {
    top: rgb(0x12262E),
    bottom: rgb(0x0B181D),
    text: rgb(0xE8F0EF),
    muted: rgb(0x8AA3A6),
    line: rgb(0x223941),
    alert: rgb(0xFF6464),
    hues: [rgb(0xEBA370), rgb(0x5FD3B0), rgb(0x7FB0FF)],
};

const LIGHT: Palette = Palette {
    top: rgb(0xF6F9F8),
    bottom: rgb(0xE6EEEC),
    text: rgb(0x12262C),
    muted: rgb(0x53696E),
    line: rgb(0xCFDBD9),
    alert: rgb(0xC42B2B),
    hues: [rgb(0xBC6227), rgb(0x0B8A6A), rgb(0x2C69D1)],
};

/// 托盘图标用的颜色，0–255
pub fn icon_hue(provider: Provider, left: f64) -> [f32; 3] {
    let c = if left <= 10.0 { DARK.alert } else { DARK.hues[provider as usize] };
    [c.r * 255.0, c.g * 255.0, c.b * 255.0]
}

/// 窗口边框颜色，COLORREF 的字节顺序
pub fn border(dark: bool) -> u32 {
    let c = if dark { DARK.line } else { LIGHT.line };
    (c.r * 255.0) as u32 | ((c.g * 255.0) as u32) << 8 | ((c.b * 255.0) as u32) << 16
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Font {
    /// Bahnschrift，中文自动落到系统的中文字体
    Light,
    Regular,
    Icon,
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Right,
    Center,
}

/// 字体等不随窗口销毁的资源
pub struct Kit {
    factory: ID2D1Factory,
    write: IDWriteFactory,
    formats: RefCell<HashMap<(Font, u32), IDWriteTextFormat>>,
    marker: ID2D1PathGeometry,
}

impl Kit {
    pub fn new() -> Result<Kit> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let marker = factory.CreatePathGeometry()?;
            let sink = marker.Open()?;
            sink.BeginFigure(Vector2 { X: -4.0, Y: -5.0 }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2 { X: 4.0, Y: -5.0 });
            sink.AddLine(Vector2 { X: 0.0, Y: 0.0 });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            Ok(Kit { factory, write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?, formats: RefCell::default(), marker })
        }
    }

    /// 用软件绘制：画面简单，省下显卡驱动占的几十 MB 内存
    pub fn target(&self, hwnd: HWND, size: D2D_SIZE_U, dpi: f32) -> Result<ID2D1HwndRenderTarget> {
        let props = D2D1_RENDER_TARGET_PROPERTIES { r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, dpiX: dpi, dpiY: dpi, ..Default::default() };
        let window = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd, pixelSize: size, presentOptions: D2D1_PRESENT_OPTIONS_NONE };
        unsafe { self.factory.CreateHwndRenderTarget(&props, &window) }
    }

    fn format(&self, font: Font, size: f32) -> Result<IDWriteTextFormat> {
        let key = (font, size.to_bits());
        if let Some(format) = self.formats.borrow().get(&key) {
            return Ok(format.clone());
        }
        let (family, weight): (PCWSTR, _) = match font {
            Font::Light => (w!("Bahnschrift"), DWRITE_FONT_WEIGHT_LIGHT),
            Font::Regular => (w!("Bahnschrift"), DWRITE_FONT_WEIGHT_NORMAL),
            Font::Icon => (w!("Segoe MDL2 Assets"), DWRITE_FONT_WEIGHT_NORMAL),
        };
        let format = unsafe {
            let format = self.write.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("zh-CN"))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            format
        };
        self.formats.borrow_mut().insert(key, format.clone());
        Ok(format)
    }

    pub fn draw(&self, target: &ID2D1HwndRenderTarget, scene: &Scene) -> Result<()> {
        let palette = if scene.dark { &DARK } else { &LIGHT };
        unsafe {
            target.BeginDraw();
            let brush = target.CreateSolidColorBrush(&palette.text, None)?;
            let pen = Pen { kit: self, target, brush, palette };
            let drawn = pen.scene(scene);
            target.EndDraw(None, None)?;
            drawn
        }
    }
}

struct Pen<'a> {
    kit: &'a Kit,
    target: &'a ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    palette: &'a Palette,
}

impl Pen<'_> {
    fn ink(&self, color: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color) };
        &self.brush
    }

    /// 按基线摆放文字，大小字混排才对得齐。返回宽度。
    fn text(&self, text: &str, font: Font, size: f32, color: Color, align: Align, x: f32, baseline: f32) -> Result<f32> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.kit.write.CreateTextLayout(&wide, &self.kit.format(font, size)?, 4096.0, 200.0)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let mut line = [DWRITE_LINE_METRICS::default()];
            let mut count = 0;
            layout.GetLineMetrics(Some(&mut line), &mut count)?;
            let width = metrics.widthIncludingTrailingWhitespace;
            let left = match align {
                Align::Left => x,
                Align::Right => x - width,
                Align::Center => x - width / 2.0,
            };
            self.target.DrawTextLayout(Vector2 { X: left, Y: baseline - line[0].baseline }, &layout, self.ink(color), D2D1_DRAW_TEXT_OPTIONS_NONE);
            Ok(width)
        }
    }

    /// 太长时截短，免得压到旁边的内容
    fn fit(&self, text: &str, size: f32, room: f32) -> Result<String> {
        let mut kept: Vec<char> = text.chars().collect();
        loop {
            let shown: String = kept.iter().collect::<String>() + if kept.len() < text.chars().count() { "…" } else { "" };
            let wide: Vec<u16> = shown.encode_utf16().collect();
            let mut metrics = DWRITE_TEXT_METRICS::default();
            unsafe { self.kit.write.CreateTextLayout(&wide, &self.kit.format(Font::Regular, size)?, 4096.0, 200.0)?.GetMetrics(&mut metrics)? };
            if metrics.width <= room || kept.pop().is_none() {
                return Ok(shown);
            }
        }
    }

    fn fill(&self, area: Area, radius: f32, color: Color) {
        let shape = D2D1_ROUNDED_RECT { rect: area.rect(), radiusX: radius, radiusY: radius };
        unsafe { self.target.FillRoundedRectangle(&shape, self.ink(color)) };
    }

    fn outline(&self, area: Area, radius: f32, width: f32, color: Color) {
        let half = width / 2.0;
        let inner = Area::new(area.x + half, area.y + half, area.w - width, area.h - width);
        let shape = D2D1_ROUNDED_RECT { rect: inner.rect(), radiusX: radius, radiusY: radius };
        unsafe { self.target.DrawRoundedRectangle(&shape, self.ink(color), width, None) };
    }

    fn scene(&self, s: &Scene) -> Result<()> {
        let slots = arrange(s.rows);
        let height = height(s.rows);
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: self.palette.top }, D2D1_GRADIENT_STOP { position: 1.0, color: self.palette.bottom }];
            let stops = self.target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: 0.0 }, endPoint: Vector2 { X: 0.0, Y: height } };
            let back = self.target.CreateLinearGradientBrush(&line, None, &stops)?;
            self.target.FillRectangle(&Area::new(0.0, 0.0, WIDTH, height).rect(), &back);
        }
        match s.page {
            Page::Limits => self.limits(s, &slots, height)?,
            Page::Settings => self.options(s)?,
        }
        let first = if s.page == Page::Limits { (Action::Settings, "\u{E713}") } else { (Action::Back, "\u{E72B}") };
        for ((action, glyph), area) in [first, (Action::Hide, "\u{E921}")].into_iter().zip(BUTTONS) {
            let hot = s.hover == Some(Spot::Action(action));
            if hot {
                self.fill(area, 8.0, fade(self.palette.text, 0.08));
            }
            let color = if hot { self.palette.text } else { self.palette.muted };
            self.text(glyph, Font::Icon, 14.0, color, Align::Center, area.x + area.w / 2.0, area.y + 23.0)?;
        }
        if let Some((_, area)) = actions(s.page).into_iter().find(|(a, _)| s.focus == Some(*a)) {
            self.outline(area, 8.0, 2.0, self.palette.hues[1]);
        }
        Ok(())
    }

    fn limits(&self, s: &Scene, slots: &[Slot], height: f32) -> Result<()> {
        let p = self.palette;
        let (headline, below) = headline(s.rows, s.now);
        self.text(&headline, Font::Light, 26.0, p.text, Align::Left, PAD, 50.0)?;
        self.text(&below, Font::Regular, 13.0, p.muted, Align::Left, PAD, 74.0)?;
        for (i, provider) in PROVIDERS.into_iter().enumerate() {
            let x = PAD + i as f32 * (COLUMN + GAP);
            self.text(provider.name(), Font::Regular, 19.0, p.text, Align::Left, x, TOP - 14.0)?;
            self.text(provider.tool(), Font::Regular, 12.0, p.muted, Align::Right, x + COLUMN, TOP - 14.0)?;
            self.fill(Area::new(x, TOP - 2.0, COLUMN, 2.0), 1.0, p.hues[i]);
        }
        for (r, (row, slot)) in s.rows.iter().zip(slots).enumerate() {
            let (x, is_blank) = (slot.x, row.limits.iter().all(Option::is_none));
            if slot.is_new {
                if slot.top > TOP {
                    self.fill(Area::new(x, slot.top - 1.0, COLUMN, 1.0), 0.0, p.line);
                }
                let base = slot.top + 26.0;
                let detail = self.fit(&row.detail, 12.0, if row.title.is_empty() { COLUMN } else { 90.0 })?;
                let side = if row.title.is_empty() { (Align::Left, x) } else { (Align::Right, x + COLUMN) };
                let taken = self.text(&detail, Font::Regular, 12.0, p.muted, side.0, side.1, base)?;
                self.text(&self.fit(&row.title, 15.0, COLUMN - taken - 12.0)?, Font::Regular, 15.0, p.text, Align::Left, x, base)?;
            }
            if is_blank {
                self.text(row.hint, Font::Regular, 12.0, p.muted, Align::Left, x, slot.top + 26.0)?;
            }
            if !row.group.is_empty() {
                self.text(&row.group, Font::Regular, 12.0, p.muted, Align::Left, x, slot.cells - 4.0)?;
            }
            let t = ((s.elapsed - r as f32 * STAGGER) / SWEEP).clamp(0.0, 1.0);
            let sweep = 1.0 - (1.0 - t).powi(4);
            for (c, limit) in row.limits.iter().enumerate() {
                if let Some(limit) = limit {
                    self.cell(limit, p.hues[row.provider as usize], (x, c), slot.cells, sweep, s.now)?;
                }
            }
        }
        let hovered = match s.hover {
            Some(Spot::Cell(r, c)) => s.rows.get(r).and_then(|row| Some((row, c, row.limits[c].as_ref()?))),
            _ => None,
        };
        let foot = match hovered {
            Some((row, c, limit)) => explain(row, s.rows, c, limit, s.now),
            None => "亮刻度是剩余额度，小三角是剩余时间。刻度比三角短，就是用快了。".into(),
        };
        self.text(&foot, Font::Regular, 12.0, p.muted, Align::Left, PAD, height - 20.0)?;
        Ok(())
    }

    fn cell(&self, limit: &Limit, hue: Color, (x, c): (f32, usize), y: f32, sweep: f32, now: i64) -> Result<()> {
        // 刻度对齐到物理像素，否则粗细会不匀
        let (mut scale, mut _scale_y) = (96.0, 96.0);
        unsafe { self.target.GetDpi(&mut scale, &mut _scale_y) };
        let scale = scale / 96.0;
        let snap = |v: f32| (v * scale).round() / scale;
        let (step, thick) = ((STEP * scale).floor() / scale, snap(2.0));
        let width = step * (TICKS - 1) as f32 + thick;
        // 左格贴列的左边，右格贴列的右边
        let x = snap(if c == 0 { x } else { x + COLUMN - width });
        let p = self.palette;
        let is_low = limit.left <= 10.0;
        let is_sure = limit.state == State::Fresh;
        let base = y + 28.0;
        let ink = if is_low { p.alert } else if is_sure { p.text } else { p.muted };
        let number = self.text(&format!("{}", limit.left.round()), Font::Light, 28.0, ink, Align::Left, x, base)?;
        self.text("%", Font::Regular, 13.0, p.muted, Align::Left, x + number + 2.0, base)?;
        self.text(PERIODS[c], Font::Regular, 12.0, p.muted, Align::Right, x + width, base)?;
        let tag = if is_low { Some(("告急", p.alert)) } else if limit.is_ahead() { Some(("偏快", hue)) } else { None };
        if let Some((word, color)) = tag {
            self.text(word, Font::Regular, 12.0, color, Align::Right, x + width, y + 74.0)?;
        }
        let note = match (limit.state, limit.resets_at) {
            (State::Reset, _) => "已恢复".into(),
            (_, Some(t)) => clock::span(t - now),
            _ if limit.left >= 100.0 => "没用过".into(),
            _ => String::new(),
        };
        self.text(&note, Font::Regular, 12.0, p.muted, Align::Left, x, y + 74.0)?;

        let floor = snap(y + 57.0);
        let lit = limit.left as f32 / 100.0 * TICKS as f32 * sweep;
        let color = if is_low { p.alert } else { hue };
        for i in 0..TICKS {
            // 剩余的刻度更长，不靠颜色也分得清
            let on = (lit - i as f32).clamp(0.0, 1.0);
            let h = 7.0 + 8.0 * on;
            let strength = if is_sure { 1.0 } else { 0.55 };
            self.fill(Area::new(x + i as f32 * step, floor - h, thick, h), thick / 2.0, fade(color, 0.22 + (strength - 0.22) * on));
        }
        if let Some(t) = limit.time_left {
            let at = x + thick / 2.0 + t as f32 * step * (TICKS - 1) as f32;
            unsafe {
                let mut moved = windows_numerics::Matrix3x2::identity();
                moved.M31 = at;
                moved.M32 = floor - 17.0;
                self.target.SetTransform(&moved);
                self.target.FillGeometry(&self.kit.marker, self.ink(fade(p.text, 0.85 * sweep)), None);
                self.target.SetTransform(&windows_numerics::Matrix3x2::identity());
            }
        }
        Ok(())
    }

    fn options(&self, s: &Scene) -> Result<()> {
        let p = self.palette;
        self.text("设置", Font::Light, 26.0, p.text, Align::Left, PAD, 50.0)?;
        for (i, (action, name, about)) in OPTIONS.into_iter().enumerate() {
            let area = option_area(i);
            if s.hover == Some(Spot::Action(action)) {
                self.fill(area, 8.0, fade(p.text, 0.05));
            }
            let (right, middle) = (area.x + area.w - 12.0, area.y + area.h / 2.0);
            self.text(name, Font::Regular, 16.0, p.text, Align::Left, PAD, area.y + 31.0)?;
            let (about, ink) = match s.notice.filter(|_| action == Action::Hotkey) {
                Some(notice) => (notice, p.alert),
                None => (about, p.muted),
            };
            self.text(about, Font::Regular, 12.0, ink, Align::Left, PAD, area.y + 51.0)?;
            match action {
                Action::Hotkey if s.recording => {
                    self.text("按下新的组合键，Esc 取消", Font::Regular, 13.0, p.hues[1], Align::Right, right, middle + 5.0)?;
                }
                Action::Hotkey => self.keys(&s.settings.hotkey.names(), right, middle)?,
                Action::Look => {
                    let name = match s.settings.look {
                        Look::Auto => "跟随系统",
                        Look::Light => "浅色",
                        Look::Dark => "深色",
                    };
                    self.text(name, Font::Regular, 14.0, p.text, Align::Right, right, middle + 5.0)?;
                }
                Action::Pin => self.switch(s.settings.pinned, right, middle),
                _ => self.switch(s.autostart, right, middle),
            }
        }
        Ok(())
    }

    fn keys(&self, names: &[String], right: f32, middle: f32) -> Result<()> {
        let mut x = right;
        for name in names.iter().rev() {
            // 先画在窗口外量宽度
            let width = (self.text(name, Font::Regular, 13.0, self.palette.text, Align::Left, -4096.0, 0.0)? + 18.0).max(30.0);
            let cap = Area::new(x - width, middle - 14.0, width, 28.0);
            self.fill(cap, 6.0, fade(self.palette.text, 0.07));
            self.outline(cap, 6.0, 1.0, self.palette.line);
            self.text(name, Font::Regular, 13.0, self.palette.text, Align::Center, cap.x + width / 2.0, middle + 4.5)?;
            x -= width + 6.0;
        }
        Ok(())
    }

    fn switch(&self, on: bool, right: f32, middle: f32) {
        let p = self.palette;
        let track = Area::new(right - 40.0, middle - 11.0, 40.0, 22.0);
        if on {
            self.fill(track, 11.0, p.hues[1]);
        } else {
            self.outline(track, 11.0, 1.5, p.muted);
        }
        let knob = Area::new(if on { track.x + 21.0 } else { track.x + 5.0 }, middle - 7.0, 14.0, 14.0);
        self.fill(knob, 7.0, if on { p.bottom } else { p.muted });
    }
}

const PERIODS: [&str; 2] = ["5 小时", "每周"];

/// 一句话里怎么称呼它；同一家只有一个账号时不用写账号名
fn name(row: &Row, rows: &[Row]) -> String {
    let is_shared = rows.iter().any(|r| r.provider == row.provider && r.title != row.title);
    let account = if is_shared { row.title.as_str() } else { "" };
    [row.provider.name(), account, &row.group].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// 开头一句话：现在最该注意什么
pub fn headline(rows: &[Row], now: i64) -> (String, String) {
    let Some((r, c, left)) = model::tightest(rows) else {
        return ("还没有额度记录".into(), "照常使用各个工具，用过一次就会出现在这里".into());
    };
    let limit = rows[r].limits[c].as_ref();
    let which = format!("{} {}", name(&rows[r], rows), PERIODS[c]);
    if left > 30.0 {
        return ("额度都还充裕".into(), format!("最少的是 {which}，剩 {}%", left.round()));
    }
    let reset = limit.and_then(|l| l.resets_at).map_or(String::new(), |t| format!("，{} 恢复", clock::moment(t, now)));
    let pace = if limit.is_some_and(Limit::is_ahead) { "。照这个速度会提前用完" } else { "" };
    (format!("{which}剩 {}%", left.round()), format!("最紧的一项{reset}{pace}"))
}

fn explain(row: &Row, rows: &[Row], c: usize, limit: &Limit, now: i64) -> String {
    let age = now - limit.observed_at;
    let seen = if age < 60 { "刚刚记录".to_string() } else { format!("{}前记录", clock::span(age)) };
    let which = format!("{} {}", name(row, rows), PERIODS[c]);
    match (limit.state, limit.resets_at) {
        (State::Reset, _) => format!("{which}：{seen}时剩 {}%，周期已过，推算为已恢复", limit.recorded_left.round()),
        (state, Some(t)) => {
            let doubt = if state == State::Stale { "，之后可能在别处用过" } else { "" };
            format!("{which}：{} 重置，{seen}{doubt}", clock::moment(t, now))
        }
        _ => format!("{which}：{seen}，开始用后才计时"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_798_000_000;

    fn row(left: f64, state: State, resets_at: Option<i64>, time_left: Option<f64>) -> Row {
        let limit = Limit { left, recorded_left: 30.0, resets_at, observed_at: NOW - 7200, state, time_left };
        Row { provider: Provider::Claude, title: "me".into(), detail: String::new(), group: String::new(), limits: [None, Some(limit)], hint: "" }
    }

    #[test]
    fn sentences() {
        assert_eq!(headline(&[], NOW).0, "还没有额度记录");
        let calm = row(89.0, State::Stale, Some(NOW + 9000), Some(0.5));
        assert_eq!(headline(std::slice::from_ref(&calm), NOW), ("额度都还充裕".into(), "最少的是 Claude 每周，剩 89%".into()));
        let tight = headline(&[calm.clone(), row(25.0, State::Fresh, Some(NOW + 9000), Some(0.5))], NOW);
        assert_eq!(tight.0, "Claude 每周剩 25%");
        assert!(tight.1.ends_with("恢复。照这个速度会提前用完"));
        let explained = |r: &Row| explain(r, &[], 1, r.limits[1].as_ref().unwrap(), NOW);
        assert!(explained(&calm).ends_with("重置，2 小时前记录，之后可能在别处用过"));
        assert_eq!(explained(&row(100.0, State::Reset, None, None)), "Claude 每周：2 小时前记录时剩 30%，周期已过，推算为已恢复");
    }

    #[test]
    fn accounts_stack_under_their_provider() {
        let base = row(50.0, State::Fresh, None, None);
        let make = |provider, title: &str, group: &str| Row { provider, title: title.into(), group: group.into(), ..base.clone() };
        let rows = [make(Provider::Claude, "a", ""), make(Provider::Claude, "b", ""), make(Provider::Gpt, "a", ""), make(Provider::Google, "g", "Gemini"), make(Provider::Google, "g", "Claude / GPT")];
        let slots = arrange(&rows);
        assert_eq!(slots.iter().map(|s| s.is_new).collect::<Vec<_>>(), [true, true, true, true, false]);
        assert!(slots[0].x == slots[1].x && slots[1].top > slots[0].cells + CELL_H);
        assert!(slots[2].top == TOP && slots[2].x > slots[0].x && slots[3].x > slots[2].x);
        assert!(height(&rows) > slots[4].cells + CELL_H);
        assert_eq!(name(&rows[1], &rows), "Claude b");
        assert_eq!(name(&rows[2], &rows), "OpenAI");
        assert_eq!(name(&rows[4], &rows), "Google Claude / GPT");

        assert_eq!(hit(Page::Limits, &rows, WIDTH - 40.0, 30.0), Some(Spot::Action(Action::Hide)));
        assert_eq!(hit(Page::Limits, &rows, slots[4].x + CELL_X[1] + 5.0, slots[4].cells + 5.0), Some(Spot::Cell(4, 1)));
        assert_eq!(hit(Page::Limits, &rows, 5.0, 300.0), None);
        assert_eq!(hit(Page::Settings, &rows, 100.0, 120.0), Some(Spot::Action(Action::Hotkey)));
    }
}
