//! 画面：版式、配色和绘制。所有尺寸都是 96 DPI 下的单位。
use crate::clock;
use crate::model::{self, Limit, Provider, Row, State, PROVIDERS};
use crate::settings::{Look, Settings};
use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::TAU;
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

pub const WIDTH: f32 = 640.0;
const PAD: f32 = 28.0;
const FOOT: f32 = 50.0;
/// 第一行账号的上沿
const TOP: f32 = 128.0;
/// 分家时，标签占掉的高度
const TABS_H: f32 = 48.0;
const TAB_GAP: f32 = 20.0;
const TAB: f32 = (WIDTH - PAD * 2.0 - TAB_GAP * 2.0) / 3.0;
const ROW: f32 = 76.0;
const CELL: f32 = 196.0;
/// 5 小时、每周
const COLUMNS: [f32; 2] = [196.0, WIDTH - PAD - CELL];
const TICKS: usize = 40;
const STEP: f32 = CELL / TICKS as f32;

/// 每行依次展开，单行 460 毫秒
const SWEEP: f32 = 0.46;
const STAGGER: f32 = 0.045;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    Settings,
    Back,
    Hide,
    /// 在总览和分家之间切换
    View,
    Tab(Provider),
    Refresh,
    Hotkey,
    Interval,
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
    /// 正在读取的几家
    pub reading: &'a [Provider],
    /// 读取图标转了多少秒；不播动画时是 0
    pub spin: f32,
    /// 上次读取是多少秒前
    pub read_ago: Option<i64>,
    /// 上次读取时出的问题
    pub trouble: Option<&'a str>,
    pub hover: Option<Spot>,
    pub focus: Option<Action>,
    pub now: i64,
    /// 打开后过了多少秒；不播动画时给一个大数
    pub elapsed: f32,
    pub dark: bool,
}

/// 只看某一家，还是全都看
pub type Showing = Option<Provider>;

/// 一行记录（一个账号的一组额度）在画面里的位置
struct Slot {
    row: usize,
    y: f32,
    /// 是否要写名字；同一账号的第二组不再写
    is_new: bool,
}

fn arrange(rows: &[Row], showing: Showing) -> Vec<Slot> {
    let top = top(showing);
    (0..rows.len())
        .filter(|&r| showing.is_none_or(|p| p == rows[r].provider))
        .enumerate()
        .map(|(i, row)| {
            let is_new = row == 0 || (rows[row - 1].provider, &rows[row - 1].title) != (rows[row].provider, &rows[row].title);
            Slot { row, y: top + i as f32 * ROW, is_new }
        })
        .collect()
}

fn top(showing: Showing) -> f32 {
    TOP + if showing.is_some() { TABS_H } else { 0.0 }
}

/// 某一家的那几行，它们总是挨着的
fn of(rows: &[Row], provider: Provider) -> &[Row] {
    let start = rows.iter().position(|r| r.provider == provider).unwrap_or(0);
    let count = rows.iter().filter(|r| r.provider == provider).count();
    &rows[start..start + count]
}

pub fn height(rows: &[Row], showing: Showing) -> f32 {
    // 分家时按最多的那家算，换标签时窗口才不会忽高忽低
    let count = match showing {
        Some(_) => PROVIDERS.iter().map(|p| of(rows, *p).len()).max().unwrap_or(0),
        None => rows.len(),
    };
    // 设置页也要放得下
    (top(showing) + count as f32 * ROW + FOOT).max(448.0)
}

pub fn sweep_seconds(rows: usize) -> f32 {
    SWEEP + STAGGER * rows as f32
}

/// 切换视图、设置（或返回）、收起
const BUTTONS: [Area; 3] = [Area::new(WIDTH - 126.0, 20.0, 34.0, 34.0), Area::new(WIDTH - 88.0, 20.0, 34.0, 34.0), Area::new(WIDTH - 50.0, 20.0, 34.0, 34.0)];

/// 刷新按钮在右下角，和收起按钮对齐
fn refresh_area(height: f32) -> Area {
    Area::new(WIDTH - 50.0, height - 41.0, 34.0, 34.0)
}

fn tab_area(provider: Provider) -> Area {
    Area::new(PAD + provider as usize as f32 * (TAB + TAB_GAP), 92.0, TAB, 40.0)
}

const OPTIONS: [(Action, &str, &str); 5] = [
    (Action::Hotkey, "呼出和收起", "在任何程序里按下就出现，再按一次收回托盘"),
    (Action::Interval, "呼出时读取额度", "离上次读取超过这个时间，才会再读一次"),
    (Action::Look, "外观", "跟随系统，或者固定一种"),
    (Action::Pin, "窗口置顶", "让看板一直浮在其他窗口上面"),
    (Action::Autostart, "开机启动", "登录 Windows 后安静地待在托盘里"),
];

fn option_area(i: usize) -> Area {
    Area::new(PAD - 12.0, 90.0 + i as f32 * 69.0, WIDTH - PAD * 2.0 + 24.0, 66.0)
}

pub fn actions(page: Page, showing: Showing, height: f32) -> Vec<(Action, Area)> {
    match page {
        Page::Limits => {
            let mut out: Vec<_> = PROVIDERS.iter().filter(|_| showing.is_some()).map(|p| (Action::Tab(*p), tab_area(*p))).collect();
            out.extend([(Action::View, BUTTONS[0]), (Action::Settings, BUTTONS[1]), (Action::Hide, BUTTONS[2]), (Action::Refresh, refresh_area(height))]);
            out
        }
        Page::Settings => {
            let mut out: Vec<_> = OPTIONS.iter().enumerate().map(|(i, o)| (o.0, option_area(i))).collect();
            out.extend([(Action::Back, BUTTONS[1]), (Action::Hide, BUTTONS[2])]);
            out
        }
    }
}

pub fn hit(page: Page, rows: &[Row], showing: Showing, x: f32, y: f32) -> Option<Spot> {
    if let Some((action, _)) = actions(page, showing, height(rows, showing)).into_iter().find(|(_, area)| area.contains(x, y)) {
        return Some(Spot::Action(action));
    }
    if page == Page::Settings {
        return None;
    }
    arrange(rows, showing)
        .iter()
        .flat_map(|slot| [(slot, 0), (slot, 1)])
        .find(|&(slot, c)| Area::new(COLUMNS[c], slot.y, CELL, ROW).contains(x, y))
        .map(|(slot, c)| Spot::Cell(slot.row, c))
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

    /// 之后画的东西都绕着这一点转过去
    fn turn(&self, angle: f32, x: f32, y: f32) {
        let (sin, cos) = angle.sin_cos();
        let turned = windows_numerics::Matrix3x2 { M11: cos, M12: sin, M21: -sin, M22: cos, M31: x - x * cos + y * sin, M32: y - x * sin - y * cos };
        unsafe { self.target.SetTransform(&turned) };
    }

    /// 太长时截短，免得压到旁边的内容
    fn fit(&self, text: &str, font: Font, size: f32, room: f32) -> Result<String> {
        let mut kept: Vec<char> = text.chars().collect();
        loop {
            let shown: String = kept.iter().collect::<String>() + if kept.len() < text.chars().count() { "…" } else { "" };
            let wide: Vec<u16> = shown.encode_utf16().collect();
            let mut metrics = DWRITE_TEXT_METRICS::default();
            unsafe { self.kit.write.CreateTextLayout(&wide, &self.kit.format(font, size)?, 4096.0, 200.0)?.GetMetrics(&mut metrics)? };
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
        let showing = s.settings.showing();
        let height = height(s.rows, showing);
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: self.palette.top }, D2D1_GRADIENT_STOP { position: 1.0, color: self.palette.bottom }];
            let stops = self.target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: 0.0 }, endPoint: Vector2 { X: 0.0, Y: height } };
            let back = self.target.CreateLinearGradientBrush(&line, None, &stops)?;
            self.target.FillRectangle(&Area::new(0.0, 0.0, WIDTH, height).rect(), &back);
        }
        match s.page {
            Page::Limits => self.limits(s, showing, height)?,
            Page::Settings => self.options(s)?,
        }
        for (action, area) in actions(s.page, showing, height) {
            let glyph = match action {
                // 画的是点了以后会变成的样子
                Action::View if showing.is_some() => "\u{E8FD}",
                Action::View => "\u{E8A9}",
                Action::Settings => "\u{E713}",
                Action::Back => "\u{E72B}",
                Action::Hide => "\u{E921}",
                Action::Refresh => "\u{E72C}",
                _ => continue,
            };
            let hot = s.hover == Some(Spot::Action(action));
            if hot {
                self.fill(area, 8.0, fade(self.palette.text, 0.08));
            }
            let color = if hot { self.palette.text } else { self.palette.muted };
            let is_turning = action == Action::Refresh && !s.reading.is_empty();
            if is_turning {
                self.turn(s.spin * TAU / 1.4, area.x + area.w / 2.0, area.y + area.h / 2.0);
            }
            let drawn = self.text(glyph, Font::Icon, 14.0, color, Align::Center, area.x + area.w / 2.0, area.y + 23.0);
            if is_turning {
                unsafe { self.target.SetTransform(&windows_numerics::Matrix3x2::identity()) };
            }
            drawn?;
        }
        if let Some((_, area)) = actions(s.page, showing, height).into_iter().find(|(a, _)| s.focus == Some(*a)) {
            self.outline(area, 8.0, 2.0, self.palette.hues[1]);
        }
        Ok(())
    }

    fn limits(&self, s: &Scene, showing: Showing, height: f32) -> Result<()> {
        let p = self.palette;
        let (headline, below) = headline(s.rows, s.now);
        // 百分比在句尾，名字长时先缩小字号，不行再截短
        let room = BUTTONS[0].x - PAD - 12.0;
        let mut size = 26.0;
        while size > 18.0 && self.fit(&headline, Font::Light, size, room)? != headline {
            size -= 1.0;
        }
        self.text(&self.fit(&headline, Font::Light, size, room)?, Font::Light, size, p.text, Align::Left, PAD, 50.0)?;
        self.text(&below, Font::Regular, 13.0, p.muted, Align::Left, PAD, 74.0)?;
        if let Some(chosen) = showing {
            for provider in PROVIDERS {
                self.tab(s, provider, provider == chosen)?;
            }
        }
        for (x, name) in COLUMNS.iter().zip(PERIODS) {
            self.text(name, Font::Regular, 12.0, p.muted, Align::Left, *x, top(showing) - 10.0)?;
        }
        for (i, slot) in arrange(s.rows, showing).iter().enumerate() {
            let (row, y) = (&s.rows[slot.row], slot.y);
            if slot.is_new {
                self.fill(Area::new(PAD, y, WIDTH - PAD * 2.0, 1.0), 0.0, p.line);
            }
            self.label(row, showing.is_some(), slot.is_new, y)?;
            if row.limits.iter().all(Option::is_none) {
                self.text(row.hint, Font::Regular, 13.0, p.muted, Align::Left, COLUMNS[0], y + 35.0)?;
            }
            let t = ((s.elapsed - i as f32 * STAGGER) / SWEEP).clamp(0.0, 1.0);
            let sweep = 1.0 - (1.0 - t).powi(4);
            for (c, limit) in row.limits.iter().enumerate() {
                if let Some(limit) = limit {
                    self.cell(limit, p.hues[row.provider as usize], COLUMNS[c], y, sweep, s.now)?;
                }
            }
        }
        let foot = match s.hover {
            Some(Spot::Cell(r, c)) => s.rows.get(r).and_then(|row| Some(explain(row, s.rows, c, row.limits[c].as_ref()?, s.now))),
            Some(Spot::Action(Action::View)) => Some(if showing.is_some() { "换成总览，所有账号排在一起" } else { "换成分家查看，一次只看一家" }.into()),
            Some(Spot::Action(Action::Tab(provider))) => Some(about(of(s.rows, provider), provider)),
            Some(Spot::Action(Action::Refresh)) if s.trouble.is_none() => s.read_ago.map(|ago| match ago {
                0..60 => "刚刚读取过，点一下再读一次".into(),
                _ => format!("{}前读取过，点一下再读一次", clock::span(ago)),
            }).or(Some("现在读取一次额度".into())),
            _ => None,
        };
        let foot = match s.hover {
            Some(Spot::Cell(..)) => foot,
            _ if !s.reading.is_empty() => Some(format!("正在读取 {}", s.reading.iter().map(|p| p.name()).collect::<Vec<_>>().join("、"))),
            _ => foot.or(s.trouble.map(Into::into)),
        };
        let foot = foot.unwrap_or_else(|| "亮刻度是剩余额度，小三角是剩余时间。刻度比三角短，就是用快了。".into());
        let room = refresh_area(height).x - PAD - 10.0;
        self.text(&self.fit(&foot, Font::Regular, 12.0, room)?, Font::Regular, 12.0, p.muted, Align::Left, PAD, height - 20.0)?;
        Ok(())
    }

    /// 标签右边写着这一家最少还剩多少，不切过去也能看到
    fn tab(&self, s: &Scene, provider: Provider, is_chosen: bool) -> Result<()> {
        let p = self.palette;
        let area = tab_area(provider);
        let is_hot = s.hover == Some(Spot::Action(Action::Tab(provider)));
        let ink = if is_chosen || is_hot { p.text } else { p.muted };
        self.text(provider.name(), Font::Regular, 17.0, ink, Align::Left, area.x, area.y + 26.0)?;
        if let Some((_, _, left)) = model::tightest(of(s.rows, provider)) {
            let ink = if left <= 10.0 { p.alert } else { p.muted };
            self.text(&format!("剩 {}%", left.round()), Font::Regular, 12.0, ink, Align::Right, area.x + area.w, area.y + 26.0)?;
        }
        let (thick, color) = if is_chosen { (2.0, p.hues[provider as usize]) } else { (1.0, p.line) };
        self.fill(Area::new(area.x, area.y + area.h - thick, area.w, thick), 0.0, color);
        Ok(())
    }

    /// 总览里先写哪一家，再写账号；分家后标签已经写了哪一家，直接写账号
    fn label(&self, row: &Row, is_split: bool, is_new: bool, y: f32) -> Result<()> {
        let p = self.palette;
        let room = COLUMNS[0] - PAD - 14.0;
        if !is_new {
            self.text(&row.group, Font::Regular, 12.0, p.muted, Align::Left, PAD, y + 35.0)?;
            return Ok(());
        }
        let (first, second) = match (is_split, row.title.is_empty()) {
            (_, true) => (if is_split { "还没有记录" } else { row.provider.name() }, &row.detail),
            (true, false) => (row.title.as_str(), &row.detail),
            (false, false) => (row.provider.name(), &row.title),
        };
        self.text(&self.fit(first, Font::Regular, 16.0, room)?, Font::Regular, 16.0, p.text, Align::Left, PAD, y + 35.0)?;
        // 先写模型组再写账号的话，账号长了也不会把组名挤掉
        let group = if second.is_empty() || row.group.is_empty() { row.group.clone() } else { format!("{}，", row.group) };
        let taken = self.text(&group, Font::Regular, 12.0, p.muted, Align::Left, PAD, y + 54.0)?;
        self.text(&self.fit(second, Font::Regular, 12.0, room - taken)?, Font::Regular, 12.0, p.muted, Align::Left, PAD + taken, y + 54.0)?;
        Ok(())
    }

    fn cell(&self, limit: &Limit, hue: Color, x: f32, y: f32, sweep: f32, now: i64) -> Result<()> {
        // 刻度对齐到物理像素，否则粗细会不匀
        let (mut scale, mut _scale_y) = (96.0, 96.0);
        unsafe { self.target.GetDpi(&mut scale, &mut _scale_y) };
        let scale = scale / 96.0;
        let snap = |v: f32| (v * scale).round() / scale;
        let (x, step, thick) = (snap(x), (STEP * scale).floor() / scale, snap(2.0));
        let p = self.palette;
        let is_low = limit.left <= 10.0;
        let is_sure = limit.state == State::Fresh;
        let base = y + 35.0;
        let ink = if is_low { p.alert } else if is_sure { p.text } else { p.muted };
        let number = self.text(&format!("{}", limit.left.round()), Font::Light, 30.0, ink, Align::Left, x, base)?;
        let percent = self.text("%", Font::Regular, 13.0, p.muted, Align::Left, x + number + 2.0, base)?;
        let tag = if is_low { Some(("告急", p.alert)) } else if limit.is_ahead() { Some(("偏快", hue)) } else { None };
        if let Some((word, color)) = tag {
            self.text(word, Font::Regular, 12.0, color, Align::Left, x + number + percent + 12.0, base)?;
        }
        let note = match (limit.state, limit.resets_at) {
            (State::Reset, _) => "已恢复".into(),
            (_, Some(t)) => clock::span(t - now),
            _ if limit.left >= 100.0 => "没用过".into(),
            _ => String::new(),
        };
        self.text(&note, Font::Regular, 12.0, p.muted, Align::Right, x + step * (TICKS - 1) as f32 + thick, base)?;

        let floor = snap(y + 64.0);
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
                Action::Interval => {
                    let value = match s.settings.refresh_minutes {
                        0 => "不读取".into(),
                        60 => "间隔 1 小时".into(),
                        minutes => format!("间隔 {minutes} 分钟"),
                    };
                    self.text(&value, Font::Regular, 14.0, p.text, Align::Right, right, middle + 5.0)?;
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

/// 鼠标停在标签上时说的话
fn about(rows: &[Row], provider: Provider) -> String {
    let Some((r, c, left)) = model::tightest(rows) else {
        return format!("{}：还没有额度记录", provider.name());
    };
    let count = rows.iter().enumerate().filter(|(i, row)| !row.title.is_empty() && (*i == 0 || rows[i - 1].title != row.title)).count();
    format!("{} 个账号，最少的是 {} {}，剩 {}%。额度记自 {}", count, name(&rows[r], rows), PERIODS[c], left.round(), provider.tool())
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
    fn one_list_or_one_provider() {
        let base = row(50.0, State::Fresh, None, None);
        let make = |provider, title: &str, group: &str| Row { provider, title: title.into(), group: group.into(), ..base.clone() };
        let rows = [make(Provider::Claude, "a", ""), make(Provider::Claude, "b", ""), make(Provider::Gpt, "a", ""), make(Provider::Google, "g", "Gemini"), make(Provider::Google, "g", "Claude / GPT")];
        let google = Some(Provider::Google);
        assert_eq!(arrange(&rows, None).iter().map(|s| s.is_new).collect::<Vec<_>>(), [true, true, true, true, false]);
        let slots = arrange(&rows, google);
        assert_eq!(slots.iter().map(|s| (s.row, s.is_new)).collect::<Vec<_>>(), [(3, true), (4, false)]);
        assert_eq!(slots[0].y, TOP + TABS_H);
        assert_eq!(height(&rows, None), TOP + ROW * 5.0 + FOOT);
        // 换标签时高度不变
        let many: Vec<Row> = (0..7).map(|i| make(Provider::Claude, &i.to_string(), "")).chain(rows[2..].to_vec()).collect();
        assert_eq!(height(&many, google), height(&many, Some(Provider::Claude)));
        assert_eq!(height(&many, google), TOP + TABS_H + ROW * 7.0 + FOOT);

        assert_eq!(name(&rows[1], &rows), "Claude b");
        assert_eq!(name(&rows[2], &rows), "OpenAI");
        assert_eq!(name(&rows[4], &rows), "Google Claude / GPT");
        assert_eq!(about(of(&rows, Provider::Google), Provider::Google), "1 个账号，最少的是 Google Gemini 每周，剩 50%。额度记自 Antigravity");
        assert_eq!(about(of(&rows[..2], Provider::Google), Provider::Google), "Google：还没有额度记录");

        let action = |a| Some(Spot::Action(a));
        assert_eq!(hit(Page::Limits, &rows, None, WIDTH - 40.0, 30.0), action(Action::Hide));
        assert_eq!(hit(Page::Limits, &rows, None, WIDTH - 110.0, 30.0), action(Action::View));
        assert_eq!(hit(Page::Limits, &rows, None, WIDTH - PAD - 5.0, 110.0), None);
        assert_eq!(hit(Page::Limits, &rows, google, WIDTH - PAD - 5.0, 110.0), action(Action::Tab(Provider::Google)));
        assert_eq!(hit(Page::Limits, &rows, None, COLUMNS[1] + 5.0, TOP + ROW * 2.0 + 5.0), Some(Spot::Cell(2, 1)));
        assert_eq!(hit(Page::Limits, &rows, google, COLUMNS[1] + 5.0, slots[1].y + 5.0), Some(Spot::Cell(4, 1)));
        assert_eq!(hit(Page::Settings, &rows, google, 100.0, 120.0), action(Action::Hotkey));
        assert_eq!(hit(Page::Settings, &rows, google, WIDTH - 110.0, 30.0), None);
        for showing in [None, google] {
            assert_eq!(hit(Page::Limits, &rows, showing, WIDTH - 30.0, height(&rows, showing) - 24.0), action(Action::Refresh));
        }
        let last = option_area(OPTIONS.len() - 1);
        assert!(last.y + last.h < height(&[], None));
    }
}
