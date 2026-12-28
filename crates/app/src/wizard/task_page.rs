use std::cell::Cell;
use std::mem::size_of;
use std::ptr::{null, null_mut, without_provenance};

use ui::dialog;
use windows_sys::core::{w, BOOL};
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, DrawTextW, GetDC, GetTextExtentPoint32W, GetTextMetricsW,
    ReleaseDC, SelectObject, DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK, LOGFONTW, TEXTMETRICW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ICON, SS_NOPREFIX};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{
    HeadingFont, BUTTON, DWLP_USER, EDIT, HEADING, MICROSOFT_PRIVACY, REFRESH_TYPOGRAPHY, STATIC,
};

const WIDTH: u16 = 346;
const GUTTER: u16 = 12;
const CONTENT_WIDTH: u16 = WIDTH - 2 * GUTTER;
const BUTTON_HEIGHT: u16 = 18;
const COMMAND_HEIGHT: u16 = 28;
const COMMAND_GAP: u16 = 5;
const PAGE_FONT_POINTS: u16 = 9;
const CONTENT: u16 = 220;
const FOOTER: u16 = 221;
const DETAILS: i32 = 222;
const PRIVACY: i32 = 223;
const PAGE_ICON: u16 = 224;
const PROGRESS_TIMER: usize = 1;
const CLICK_TASK_ACTION: u32 = TDM_CLICK_BUTTON as u32;

#[derive(Default)]
pub(crate) struct TaskPage<'a> {
    pub(crate) title: &'a str,
    pub(crate) instruction: &'a str,
    pub(crate) content: &'a str,
    pub(crate) scroll_content: bool,
    pub(crate) details: &'a str,
    pub(crate) details_label: &'a str,
    pub(crate) footer: &'a str,
    pub(crate) buttons: &'a [(i32, &'a str)],
    pub(crate) command_links: bool,
    pub(crate) stack_actions: bool,
    pub(crate) default_button: Option<i32>,
    pub(crate) icon: Option<u16>,
    pub(crate) hide_cancel: bool,
    pub(crate) privacy_link: bool,
    pub(crate) progress: Option<&'a dyn Fn() -> bool>,
    pub(crate) on_cancel: Option<&'a dyn Fn()>,
}

impl TaskPage<'_> {
    pub(crate) fn show(&self, owner: HWND) -> Option<i32> {
        let [body_lines, footer_lines] = measure_lines(owner, [self.content, self.footer]);
        let mut y = 33;
        let content = TextBlock::new(self.content, y, body_lines, 12, self.scroll_content);
        y = content.end();
        let progress_row = y;
        if self.progress.is_some() {
            y += 12;
        }

        let mut commands = Vec::new();
        let mut actions = Vec::new();
        for &(id, label) in self.buttons {
            let description = self.command_links.then(|| label.split_once('\n')).flatten();
            if let Some((title, _)) = description {
                commands.push((id, title, y, COMMAND_HEIGHT, true));
                y += COMMAND_HEIGHT + COMMAND_GAP;
            } else if self.stack_actions && !matches!(id, IDCANCEL | IDCLOSE) {
                commands.push((id, label, y, BUTTON_HEIGHT, false));
                y += BUTTON_HEIGHT + COMMAND_GAP;
            } else {
                actions.push((id, label));
            }
        }
        if !self.hide_cancel {
            actions.push((IDCANCEL, "Cancel"));
        }

        if !commands.is_empty() && !self.footer.is_empty() {
            y += 3;
        }
        let footer = TextBlock::new(self.footer, y, footer_lines, 7, false);
        y = footer.end();
        let extras_row = y;
        if self.privacy_link || !self.details.is_empty() {
            y += BUTTON_HEIGHT + 8;
        }
        let actions_row = y;
        if !actions.is_empty() {
            y += BUTTON_HEIGHT;
        }

        let default_button = self
            .default_button
            .unwrap_or_else(|| self.buttons.first().map_or(IDCANCEL, |&(id, _)| id));
        let mut template =
            dialog::Template::with_point_size(self.title, WIDTH, y + GUTTER, PAGE_FONT_POINTS);
        let heading_indent = if self.icon.is_some() {
            template.add(
                STATIC,
                PAGE_ICON,
                SS_ICON | SS_CENTERIMAGE,
                0,
                [GUTTER, 8, 24, 23],
                "",
            );
            29
        } else {
            0
        };
        template.add(
            STATIC,
            HEADING,
            SS_NOPREFIX,
            0,
            [
                GUTTER + heading_indent,
                10,
                CONTENT_WIDTH - heading_indent,
                20,
            ],
            self.instruction,
        );
        content.add(&mut template, CONTENT);
        for (id, title, y, height, has_note) in commands {
            let style = if has_note {
                WS_TABSTOP
                    | if id == default_button {
                        BS_DEFCOMMANDLINK
                    } else {
                        BS_COMMANDLINK
                    } as u32
            } else {
                button_style(id, default_button) | BS_LEFT as u32
            };
            template.add(
                BUTTON,
                id as u16,
                style,
                0,
                [GUTTER, y, CONTENT_WIDTH, height],
                title,
            );
        }
        footer.add(&mut template, FOOTER);
        if !self.details.is_empty() {
            add_button(
                &mut template,
                DETAILS,
                self.details_label,
                GUTTER,
                extras_row,
                default_button,
            );
        }
        if self.privacy_link {
            let label = "Microsoft Privacy Statement";
            add_button(
                &mut template,
                PRIVACY,
                label,
                WIDTH - GUTTER - button_width(label),
                extras_row,
                default_button,
            );
        }
        let actions_width: u16 = actions
            .iter()
            .map(|(_, label)| button_width(label) + 4)
            .sum();
        let mut x = WIDTH - GUTTER - actions_width.saturating_sub(4);
        for &(id, label) in &actions {
            add_button(&mut template, id, label, x, actions_row, default_button);
            x += button_width(label) + 4;
        }

        let context = PageDialog {
            page: self,
            heading: HeadingFont::default(),
            icon: Cell::new(null_mut()),
            finished: Cell::new(false),
            default_button,
            progress_row,
        };
        let result =
            unsafe { template.show_custom(owner, Some(page_proc), &raw const context as LPARAM) };
        (result != -1).then_some(result as i32)
    }
}

struct TextBlock<'a> {
    text: &'a str,
    y: u16,
    height: u16,
    scroll: bool,
}

impl<'a> TextBlock<'a> {
    fn new(text: &'a str, y: u16, lines: usize, max_lines: usize, force_scroll: bool) -> Self {
        let scroll = force_scroll || lines > max_lines;
        Self {
            text,
            y,
            height: lines.min(max_lines) as u16 * 8
                + if lines == 0 {
                    0
                } else if scroll {
                    6
                } else {
                    2
                },
            scroll,
        }
    }

    fn end(&self) -> u16 {
        self.y + self.height + u16::from(self.height != 0) * 7
    }

    fn add(&self, template: &mut dialog::Template, id: u16) {
        if self.height == 0 {
            return;
        }
        let bounds = [GUTTER, self.y, CONTENT_WIDTH, self.height];
        if self.scroll {
            let text = self.text.replace('\n', "\r\n");
            template.add(
                EDIT,
                id,
                WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
                WS_EX_CLIENTEDGE,
                bounds,
                &text,
            );
        } else {
            template.add(STATIC, id, SS_NOPREFIX, 0, bounds, self.text);
        }
    }
}

fn measure_lines(owner: HWND, texts: [&str; 2]) -> [usize; 2] {
    let fallback = || texts.map(|text| text.lines().map(wrapped_lines).sum());
    // Match the template font and the dialog manager's horizontal base unit.
    unsafe {
        let dc = GetDC(owner);
        if dc.is_null() {
            return fallback();
        }
        let dpi = GetDpiForWindow(owner).max(96);
        let mut font_spec = LOGFONTW {
            lfHeight: -(i32::from(PAGE_FONT_POINTS) * dpi as i32 + 36) / 72,
            ..Default::default()
        };
        let face: Vec<_> = "Segoe UI".encode_utf16().collect();
        font_spec.lfFaceName[..face.len()].copy_from_slice(&face);
        let font = CreateFontIndirectW(&font_spec);
        if font.is_null() {
            ReleaseDC(owner, dc);
            return fallback();
        }
        let old = SelectObject(dc, font);
        let mut alphabet = SIZE::default();
        let mut metrics = TEXTMETRICW::default();
        let measured = !old.is_null()
            && GetTextExtentPoint32W(
                dc,
                w!("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"),
                52,
                &mut alphabet,
            ) != 0
            && GetTextMetricsW(dc, &mut metrics) != 0;
        let lines = if measured && metrics.tmHeight > 0 {
            let base = (alphabet.cx / 26 + 1) / 2;
            let width = (i32::from(CONTENT_WIDTH) * base / 4 - 2).max(1);
            texts.map(|text| {
                if text.is_empty() {
                    return 0;
                }
                let text: Vec<_> = text.encode_utf16().collect();
                let mut rect = RECT {
                    right: width,
                    ..Default::default()
                };
                let height = DrawTextW(
                    dc,
                    text.as_ptr(),
                    text.len() as i32,
                    &mut rect,
                    DT_CALCRECT | DT_NOPREFIX | DT_WORDBREAK,
                );
                ((height.max(1) + metrics.tmHeight - 1) / metrics.tmHeight) as usize
            })
        } else {
            fallback()
        };
        if !old.is_null() {
            SelectObject(dc, old);
        }
        DeleteObject(font);
        ReleaseDC(owner, dc);
        lines
    }
}

fn wrapped_lines(text: &str) -> usize {
    const COLUMNS: usize = 65;
    let mut lines = 1;
    let mut used = 0;
    for word in text.split_whitespace() {
        let width = word
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum::<usize>();
        if used != 0 && used + 1 + width > COLUMNS {
            lines += 1;
            used = 0;
        }
        if width > COLUMNS {
            lines += (width - 1) / COLUMNS;
            used = (width - 1) % COLUMNS + 1;
        } else {
            used += usize::from(used != 0) + width;
        }
    }
    lines
}

fn button_width(label: &str) -> u16 {
    (label.chars().count() as u16 * 4 + 14).max(53)
}

fn button_style(id: i32, default_button: i32) -> u32 {
    WS_TABSTOP
        | (if id == default_button {
            BS_DEFPUSHBUTTON
        } else {
            BS_PUSHBUTTON
        }) as u32
}

fn add_button(
    template: &mut dialog::Template,
    id: i32,
    label: &str,
    x: u16,
    y: u16,
    default_button: i32,
) {
    template.add(
        BUTTON,
        id as u16,
        button_style(id, default_button),
        0,
        [x, y, button_width(label), BUTTON_HEIGHT],
        label,
    );
}

struct PageDialog<'a> {
    page: &'a TaskPage<'a>,
    heading: HeadingFont,
    icon: Cell<HICON>,
    finished: Cell<bool>,
    default_button: i32,
    progress_row: u16,
}

impl PageDialog<'_> {
    unsafe fn apply_notes(&self, hwnd: HWND) {
        if !self.page.command_links {
            return;
        }
        for &(id, label) in self.page.buttons {
            if let Some((_, note)) = label.split_once('\n') {
                let note: Vec<_> = note.encode_utf16().chain([0]).collect();
                SendDlgItemMessageW(hwnd, id, BCM_SETNOTE, 0, note.as_ptr() as LPARAM);
            }
        }
    }

    fn cancel(&self) {
        if let Some(on_cancel) = self.page.on_cancel {
            on_cancel();
        }
    }

    unsafe fn finish(&self, hwnd: HWND, action: i32) -> BOOL {
        if self.finished.replace(true) {
            return 1;
        }
        if action == IDCANCEL || action == -1 {
            self.cancel();
        }
        EndDialog(hwnd, action as isize)
    }

    unsafe fn apply_typography(&self, hwnd: HWND) {
        self.heading.apply(hwnd, &[HEADING], 18);
        let Some(resource) = self.page.icon else {
            return;
        };
        let control = GetDlgItem(hwnd, i32::from(PAGE_ICON));
        if control.is_null() {
            return;
        }
        let dpi = GetDpiForWindow(hwnd);
        let side = ((dpi.max(96) * 28 + 48) / 96) as i32;
        let mut image = null_mut();
        if LoadIconWithScaleDown(
            GetModuleHandleW(null()),
            without_provenance(usize::from(resource)),
            side,
            side,
            &mut image,
        ) >= 0
            && !image.is_null()
        {
            SendMessageW(control, STM_SETICON, image as WPARAM, 0);
            let old = self.icon.replace(image);
            if !old.is_null() {
                DestroyIcon(old);
            }
        }
    }
}

impl Drop for PageDialog<'_> {
    fn drop(&mut self) {
        let image = self.icon.get();
        if !image.is_null() {
            unsafe { DestroyIcon(image) };
        }
    }
}

unsafe extern "system" fn page_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, DWLP_USER, lparam);
    }
    let context = GetWindowLongPtrW(hwnd, DWLP_USER) as *const PageDialog<'_>;
    let Some(context) = context.as_ref() else {
        return 0;
    };
    match message {
        WM_INITDIALOG => {
            if context.page.progress.is_some() {
                if SetTimer(hwnd, PROGRESS_TIMER, 80, None) == 0 {
                    context.finish(hwnd, -1);
                    return 1;
                }
                create_progress(hwnd, context.progress_row);
            }
            context.apply_notes(hwnd);
            context.apply_typography(hwnd);
            ui::controls::install(hwnd);
            let button = GetDlgItem(hwnd, context.default_button);
            if button.is_null() {
                1
            } else {
                SetFocus(button);
                0
            }
        }
        WM_DPICHANGED => {
            PostMessageW(hwnd, REFRESH_TYPOGRAPHY, 0, 0);
            0
        }
        REFRESH_TYPOGRAPHY => {
            context.apply_typography(hwnd);
            1
        }
        WM_TIMER if wparam == PROGRESS_TIMER => {
            if !context.finished.get()
                && context.page.progress.is_some_and(|finished| finished())
                && !context.finished.get()
            {
                KillTimer(hwnd, PROGRESS_TIMER);
                context.finish(hwnd, IDOK);
            }
            1
        }
        WM_CLOSE => {
            context.finish(hwnd, IDCANCEL);
            1
        }
        WM_NCDESTROY => {
            if !context.finished.replace(true) {
                context.cancel();
            }
            0
        }
        WM_COMMAND | CLICK_TASK_ACTION => {
            if message == WM_COMMAND && (wparam >> 16) != BN_CLICKED as usize {
                return 0;
            }
            (match (wparam & 0xffff) as i32 {
                IDCANCEL => context.finish(hwnd, IDCANCEL),
                DETAILS if !context.page.details.is_empty() => {
                    dialog::report(hwnd, context.page.details_label, context.page.details);
                    1
                }
                PRIVACY if context.page.privacy_link => {
                    crate::platform::open_external(hwnd, MICROSOFT_PRIVACY);
                    1
                }
                id if context.page.buttons.iter().any(|&(action, _)| id == action) => {
                    context.finish(hwnd, id)
                }
                _ => 0,
            }) as isize
        }
        _ => 0,
    }
}

unsafe fn create_progress(hwnd: HWND, y: u16) {
    let mut animate: BOOL = 0;
    SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animate).cast(), 0);
    if animate == 0
        || InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        }) == 0
    {
        return;
    }
    let mut bounds = RECT {
        left: i32::from(GUTTER),
        top: i32::from(y),
        right: i32::from(GUTTER + CONTENT_WIDTH),
        bottom: i32::from(y + 5),
    };
    if MapDialogRect(hwnd, &mut bounds) == 0 {
        return;
    }
    let progress = CreateWindowExW(
        0,
        PROGRESS_CLASSW,
        null(),
        WS_CHILD | WS_VISIBLE | PBS_MARQUEE,
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
        hwnd,
        std::ptr::null_mut(),
        GetModuleHandleW(null()),
        null(),
    );
    if !progress.is_null() {
        SendMessageW(progress, PBM_SETMARQUEE, 1, 28);
    }
}
