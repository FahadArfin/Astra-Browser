mod archive;
mod frankerfacez_chat;
pub(crate) mod pins;
mod window;

pub(crate) use frankerfacez_chat::Chat as FrankerFaceZChat;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::task_ui::ExtensionProcessSample;
use engine::extensions::{self, Item, PageKind, Pages};
use model::Action;
use ui::dialog::{self, ChoiceIcon};
use webview2_com::{
    CoTaskMemPWSTR, GetProcessExtendedInfosCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2Environment, ICoreWebView2Environment13,
        ICoreWebView2FrameInfo2, ICoreWebView2ProcessExtendedInfoCollection,
        COREWEBVIEW2_PROCESS_KIND, COREWEBVIEW2_PROCESS_KIND_RENDERER,
    },
};
use windows::core::{Interface, BOOL, PWSTR};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;

type Post = Rc<dyn Fn(Box<dyn FnOnce()>)>;
type OpenUrl = Rc<dyn Fn(&'static str)>;

const BITWARDEN_VAULT_CHOICE: &str = "Open Bitwarden cloud web vault…";

thread_local! {
    // Each regular browser process owns exactly one profile. Keep the
    // manager's view of reviewed pages current across overlapping dialogs.
    static PAGE_REGISTRY: RefCell<Option<HashMap<String, Pages>>> = const { RefCell::new(None) };
    static OPEN_MANAGERS: RefCell<HashSet<HWND>> = RefCell::new(HashSet::new());
}

#[derive(Default)]
struct ExtensionFrames {
    by_id: HashMap<[u8; 32], BTreeMap<u32, usize>>,
    renderers: HashMap<u32, FrameCounts>,
    unreadable: bool,
    incomplete: bool,
}

impl ExtensionFrames {
    fn matching_renderers(&self, id: &str) -> Option<&BTreeMap<u32, usize>> {
        let id = <&[u8; 32]>::try_from(id.as_bytes()).ok()?;
        self.by_id.get(id)
    }

    fn roles<'a>(
        &self,
        profile_ids: impl Iterator<Item = &'a str>,
    ) -> HashMap<u32, ExtensionFrameRole> {
        let mut matches = HashMap::<u32, (usize, usize)>::new();
        let mut seen = HashSet::new();
        for id in profile_ids.filter(|id| seen.insert(*id)) {
            if let Some(pids) = self.matching_renderers(id) {
                for (&pid, &count) in pids {
                    let (origins, frames) = matches.entry(pid).or_default();
                    *origins += 1;
                    *frames += count;
                }
            }
        }
        matches
            .into_iter()
            .map(|(pid, (origins, matching))| {
                let counts = &self.renderers[&pid];
                let role = if origins > 1 {
                    ExtensionFrameRole::Shared
                } else if counts.known > matching {
                    ExtensionFrameRole::Mixed
                } else if self.incomplete || counts.unreadable > 0 {
                    ExtensionFrameRole::Match
                } else {
                    ExtensionFrameRole::SingleExtension
                };
                (pid, role)
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtensionFrameRole {
    Shared,
    Mixed,
    Match,
    SingleExtension,
}

impl ExtensionFrameRole {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Shared => "Shared extension frames",
            Self::Mixed => "Mixed extension frames",
            Self::Match => "Extension frame match",
            Self::SingleExtension => "One extension observed",
        }
    }

    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::Shared => "Frame addresses in this renderer matched multiple profile extensions.",
            Self::Mixed => {
                "This renderer had a profile extension frame and frames with other readable addresses."
            }
            Self::Match => {
                "A profile extension frame matched this renderer. Frame coverage was incomplete."
            }
            Self::SingleExtension => {
                "All captured frame addresses in this renderer matched one profile extension."
            }
        }
    }
}

#[derive(Default)]
struct FrameCounts {
    known: usize,
    unreadable: usize,
}

type FrameCapture = Result<ExtensionFrames, &'static str>;
const TASK_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct TaskResults {
    items: Option<Result<Vec<Item>, String>>,
    frames: Option<FrameCapture>,
}

pub(crate) struct TaskLookup {
    started: Instant,
    results: Rc<RefCell<TaskResults>>,
}

pub(crate) struct TaskInventory {
    items: Vec<Item>,
    frames: FrameCapture,
}

impl TaskInventory {
    pub(crate) fn frame_names(&self) -> HashMap<u32, String> {
        let mut names = HashMap::<u32, String>::new();
        if let Ok(frames) = &self.frames {
            for item in &self.items {
                if let Some(pids) = frames.matching_renderers(&item.id) {
                    for &pid in pids.keys() {
                        let label = names.entry(pid).or_default();
                        if label.len() < 256 {
                            if !label.is_empty() {
                                label.push_str(", ");
                            }
                            label.extend(display(&item.name).chars().take(96));
                        }
                    }
                }
            }
        }
        names
    }

    pub(crate) fn frame_roles(&self) -> HashMap<u32, ExtensionFrameRole> {
        self.frames.as_ref().map_or_else(
            |_| HashMap::new(),
            |frames| frames.roles(self.items.iter().map(|item| item.id.as_str())),
        )
    }
}

impl TaskLookup {
    pub(crate) fn start(core: &ICoreWebView2, env: Option<&ICoreWebView2Environment>) -> Self {
        let started = Instant::now();
        let results = Rc::new(RefCell::new(TaskResults::default()));
        let weak = Rc::downgrade(&results);
        extensions::list(core, move |items| {
            if let Some(results) = weak.upgrade() {
                results.borrow_mut().items = Some(items);
            }
        });

        if let Some(env) = env.and_then(|env| env.cast::<ICoreWebView2Environment13>().ok()) {
            let weak = Rc::downgrade(&results);
            let callback =
                GetProcessExtendedInfosCompletedHandler::create(Box::new(move |status, infos| {
                    if let Some(results) = weak.upgrade() {
                        let frames = if started.elapsed() >= TASK_LOOKUP_TIMEOUT {
                            Err("WebView2 frame attribution timed out.")
                        } else {
                            status
                                .ok()
                                .and(infos)
                                .and_then(extension_frames)
                                .ok_or("WebView2 frame attribution could not be captured.")
                        };
                        results.borrow_mut().frames = Some(frames);
                    }
                    Ok(())
                }));
            if unsafe { env.GetProcessExtendedInfos(&callback) }.is_err() {
                results.borrow_mut().frames =
                    Some(Err("WebView2 rejected the frame attribution request."));
            }
        } else {
            results.borrow_mut().frames = Some(Err(
                "Frame attribution is unavailable in this WebView2 environment.",
            ));
        }

        Self { started, results }
    }

    pub(crate) fn take_ready(&self) -> Option<Result<TaskInventory, String>> {
        let expired = self.started.elapsed() >= TASK_LOOKUP_TIMEOUT;
        let mut results = self.results.borrow_mut();
        if !expired && results.frames.is_none() && !matches!(results.items.as_ref(), Some(Err(_))) {
            return None;
        }
        let items = match results.items.take() {
            Some(items) => items,
            None if expired => {
                Err("WebView2 did not return an extension inventory in time.".into())
            }
            None => return None,
        };
        let frames = results
            .frames
            .take()
            .unwrap_or(Err("WebView2 frame attribution timed out."));
        Some(items.map(|items| TaskInventory { items, frames }))
    }
}

fn extension_frames(infos: ICoreWebView2ProcessExtendedInfoCollection) -> Option<ExtensionFrames> {
    let mut frames = ExtensionFrames::default();
    // Bound the on-demand snapshot, since pages can create arbitrary frame trees.
    const CAPTURE_LIMIT: u32 = 1_024;
    let mut remaining = CAPTURE_LIMIT;
    unsafe {
        let mut count = 0;
        infos.Count(&mut count).ok()?;
        frames.incomplete = count > CAPTURE_LIMIT;
        for index in 0..count.min(CAPTURE_LIMIT) {
            if remaining == 0 {
                frames.incomplete = true;
                break;
            }
            let Ok(process) = infos.GetValueAtIndex(index) else {
                frames.incomplete = true;
                continue;
            };
            let Ok(info) = process.ProcessInfo() else {
                frames.incomplete = true;
                continue;
            };
            let mut kind = COREWEBVIEW2_PROCESS_KIND(-1);
            if info.Kind(&mut kind).is_err() {
                frames.incomplete = true;
                continue;
            }
            if kind != COREWEBVIEW2_PROCESS_KIND_RENDERER {
                continue;
            }
            let mut pid = 0;
            if info.ProcessId(&mut pid).is_err() || pid <= 0 {
                frames.incomplete = true;
                continue;
            }
            let pid = pid as u32;
            let mut counts = FrameCounts::default();
            let mut has_extension = false;
            let Ok(iter) = process
                .AssociatedFrameInfos()
                .and_then(|list| list.GetIterator())
            else {
                frames.incomplete = true;
                continue;
            };
            let mut current = BOOL::default();
            if iter.HasCurrent(&mut current).is_err() {
                frames.incomplete = true;
                continue;
            }
            while current.as_bool() {
                if remaining == 0 {
                    frames.incomplete = true;
                    break;
                }
                remaining -= 1;
                match iter
                    .GetCurrent()
                    .and_then(|frame| frame.cast::<ICoreWebView2FrameInfo2>())
                {
                    Ok(frame) => {
                        let mut source = PWSTR::null();
                        let source_result = frame.Source(&mut source);
                        let _source_owner = CoTaskMemPWSTR::from(source);
                        let address = if source_result.is_ok() && !source.is_null() {
                            source.as_wide()
                        } else {
                            &[]
                        };
                        if address.is_empty() {
                            counts.unreadable += 1;
                        } else {
                            counts.known += 1;
                            if let Some(id) = extension_origin_id(address) {
                                let pids = frames.by_id.entry(id).or_default();
                                *pids.entry(pid).or_default() += 1;
                                has_extension = true;
                            }
                        }
                    }
                    Err(_) => counts.unreadable += 1,
                }
                if iter.MoveNext(&mut current).is_err() {
                    frames.incomplete = true;
                    break;
                }
            }
            frames.unreadable |= counts.unreadable > 0;
            if has_extension {
                frames.renderers.insert(pid, counts);
            }
        }
    }
    Some(frames)
}

fn extension_origin_id(source: &[u16]) -> Option<[u8; 32]> {
    const PREFIX: &[u8] = b"chrome-extension://";
    let (scheme, path) = source.split_at_checked(PREFIX.len())?;
    if !scheme
        .iter()
        .copied()
        .eq(PREFIX.iter().copied().map(u16::from))
    {
        return None;
    }
    let (id, suffix) = path.split_at_checked(32)?;
    if suffix.first() != Some(&u16::from(b'/')) {
        return None;
    }
    let mut bytes = [0; 32];
    for (byte, &unit) in bytes.iter_mut().zip(id) {
        if !(u16::from(b'a')..=u16::from(b'p')).contains(&unit) {
            return None;
        }
        *byte = unit as u8;
    }
    Some(bytes)
}

pub(crate) enum TaskInventoryAction {
    Refresh,
    FindProcess(u32),
}

pub(crate) fn show_task_inventory<'a>(
    hwnd: HWND,
    inventory: Result<TaskInventory, String>,
    unmatched: &[u32],
    process_sample: impl Fn(u32) -> Option<&'a ExtensionProcessSample>,
) -> Option<TaskInventoryAction> {
    const TITLE: &str = "Task Manager · Profile extensions";
    let TaskInventory { mut items, frames } = match inventory {
        Ok(inventory) => inventory,
        Err(error) => {
            dialog::info(hwnd, TITLE, &error);
            return show_unmatched_renderers(hwnd, unmatched, &process_sample);
        }
    };
    if items.is_empty() && unmatched.is_empty() {
        dialog::info(
            hwnd,
            TITLE,
            "WebView2 reported no extensions in this Astra profile.",
        );
        return None;
    }
    items.sort_by(|a, b| {
        a.is_runtime_component()
            .cmp(&b.is_runtime_component())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let status = |item: &Item| {
        if item.is_runtime_component() {
            "WebView2 component"
        } else {
            state_label(item.enabled)
        }
    };
    let mut choices = items
        .iter()
        .map(|item| {
            format!(
                "{} · {} · {} · {}",
                display(&item.name),
                status(item),
                frame_status(&frames, &item.id),
                display(&item.id)
            )
        })
        .collect::<Vec<_>>();
    if !unmatched.is_empty() {
        choices.push(format!(
            "Classified extension renderers without inventory matches · {}",
            unmatched.len()
        ));
    }
    choices.push("Refresh extension snapshot".into());
    while let Some(index) = dialog::pick(hwnd, TITLE, &choices) {
        if index == items.len() && !unmatched.is_empty() {
            if let Some(action) = show_unmatched_renderers(hwnd, unmatched, &process_sample) {
                return Some(action);
            }
            continue;
        }
        let Some(item) = items.get(index) else {
            return Some(TaskInventoryAction::Refresh);
        };
        let sampled_pids = frames
            .as_ref()
            .ok()
            .and_then(|frames| frames.matching_renderers(&item.id))
            .into_iter()
            .flat_map(|pids| pids.keys().copied())
            .filter(|&pid| process_sample(pid).is_some())
            .collect::<Vec<_>>();
        if !sampled_pids.is_empty() {
            let mut actions = vec!["View frame associations and process counters".into()];
            actions.extend(
                sampled_pids
                    .iter()
                    .map(|pid| format!("Find PID {pid} in Task Manager")),
            );
            let title = format!("Extension details · {}", display(&item.name));
            match dialog::pick(hwnd, &title, &actions) {
                Some(0) => {}
                Some(index) => {
                    return sampled_pids
                        .get(index - 1)
                        .copied()
                        .map(TaskInventoryAction::FindProcess);
                }
                None => continue,
            }
        }
        let usage = frame_report(&frames, &item.id, &process_sample);
        dialog::report(
            hwnd,
            "Extension process attribution",
            &format!(
                "{}\n{}\n\nExtension ID\n{}\n\n{usage}\n\n\
                 Matching frame addresses come from the WebView2 environment. Process counters cover the entire renderer. \
                 A renderer can appear under multiple extensions. \
                 Separate usage for extension workers and scripts injected into web pages is unavailable.",
                display(&item.name), status(item), display(&item.id)
            ),
        );
    }
    None
}

fn show_unmatched_renderers<'a>(
    hwnd: HWND,
    pids: &[u32],
    process_sample: &impl Fn(u32) -> Option<&'a ExtensionProcessSample>,
) -> Option<TaskInventoryAction> {
    const TITLE: &str = "Classified extension renderers without inventory matches";
    if pids.is_empty() {
        return None;
    }
    let mut choices = vec!["View process counters".into()];
    choices.extend(
        pids.iter()
            .map(|pid| format!("Find PID {pid} in Task Manager")),
    );
    while let Some(index) = dialog::pick(hwnd, TITLE, &choices) {
        if index > 0 {
            return pids
                .get(index - 1)
                .copied()
                .map(TaskInventoryAction::FindProcess);
        }
        let mut report = String::from(
            "WebView2 process flags identify these as extension renderers. This snapshot has no \
             matching frame for an extension in the profile inventory. Counters cover each \
             entire renderer process.",
        );
        append_memory_totals(&mut report, pids.iter().copied().map(process_sample));
        for &pid in pids {
            if let Some(sample) = process_sample(pid) {
                let _ = write!(report, "\n\n{}", sample.detail(pid));
            }
        }
        dialog::report(hwnd, TITLE, &report);
    }
    None
}

fn frame_status(capture: &FrameCapture, id: &str) -> String {
    let Ok(frames) = capture else {
        return "Frame data unavailable".into();
    };
    let Some(pids) = frames.matching_renderers(id) else {
        return if frames.incomplete {
            "No match in captured frames · Partial capture".into()
        } else if frames.unreadable {
            "No match in readable frames".into()
        } else {
            "No matching frame".into()
        };
    };
    let count = pids.len();
    let noun = if count == 1 { "renderer" } else { "renderers" };
    let sharing = if pids
        .iter()
        .any(|(pid, matches)| frames.renderers[pid].known > *matches)
    {
        " · Other frame addresses observed"
    } else {
        ""
    };
    let capture = if frames.incomplete {
        " · Partial capture"
    } else {
        ""
    };
    format!("{count} matching {noun}{sharing}{capture}")
}

fn frame_report<'a>(
    capture: &FrameCapture,
    id: &str,
    process_sample: &impl Fn(u32) -> Option<&'a ExtensionProcessSample>,
) -> String {
    let frames = match capture {
        Ok(frames) => frames,
        Err(reason) => return (*reason).into(),
    };
    let Some(pids) = frames.matching_renderers(id) else {
        return format!("{} in this snapshot.", frame_status(capture, id));
    };
    let mut report = String::from("Renderer processes with matching frames at capture");
    if frames.incomplete {
        report.push_str("\nFrame capture was partial. Totals cover the captured matches.");
    }
    append_memory_totals(&mut report, pids.keys().copied().map(process_sample));
    for (&pid, &matches) in pids {
        let counts = &frames.renderers[&pid];
        let other = counts.known.saturating_sub(matches);
        if let Some(sample) = process_sample(pid) {
            let _ = write!(report, "\n\n{}", sample.detail(pid));
        } else {
            let _ = write!(report, "\n\nPID {pid} · Process counters unavailable");
        }
        let _ = write!(
            report,
            "\nMatching frames {matches} · Other frame addresses {other}"
        );
        if counts.unreadable > 0 {
            let _ = write!(
                report,
                " · Unreadable frame addresses {}",
                counts.unreadable
            );
        }
    }
    report
}

fn append_memory_totals<'a>(
    report: &mut String,
    samples: impl ExactSizeIterator<Item = Option<&'a ExtensionProcessSample>>,
) {
    let count = samples.len();
    let mut private = 0u64;
    let mut private_readable = 0;
    let mut commit = 0u64;
    let mut commit_readable = 0;
    for sample in samples.flatten() {
        if let Some(bytes) = sample.private {
            private = private.saturating_add(bytes);
            private_readable += 1;
        }
        if let Some(bytes) = sample.commit {
            commit = commit.saturating_add(bytes);
            commit_readable += 1;
        }
    }
    let reading = |bytes, readable| {
        if readable == 0 {
            "Unavailable".into()
        } else {
            format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
        }
    };
    let _ = write!(
        report,
        "\n\nWhole-process memory totals\nPrivate working set {} ({private_readable}/{count} readable)\n\
         Private commit {} ({commit_readable}/{count} readable)",
        reading(private, private_readable),
        reading(commit, commit_readable)
    );
}

pub fn disabled(
    hwnd: HWND,
    window: u64,
    inventory: &[String],
    post: Post,
    open_url: OpenUrl,
    settings: &model::Settings,
) {
    let inventory = inventory.to_vec();
    let shortcut_settings = shortcut_snapshot(settings);
    post(Box::new(move || {
        if unsafe { IsWindow(hwnd) } == 0 {
            return;
        }
        review_only(
            hwnd,
            &inventory,
            Ok(window),
            open_url.as_ref(),
            &shortcut_settings,
        );
    }));
}

#[derive(Clone, Copy)]
pub(crate) enum EntryPoint {
    Toolbar(u64),
    Reading,
    Manager,
    ActionPicker(ActionScope),
    Pinned([u8; 32]),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionScope {
    All,
    PasswordManagers,
}

pub(crate) struct Context<'a> {
    pub(crate) profile_dir: &'a Path,
    pub(crate) core: &'a ICoreWebView2,
    pub(crate) frankerfacez_chat: Option<FrankerFaceZChat>,
}

pub(crate) fn show(
    hwnd: HWND,
    entry: EntryPoint,
    context: Context<'_>,
    inventory: &[String],
    post: Post,
    open_url: OpenUrl,
    settings: &model::Settings,
) {
    if !OPEN_MANAGERS.with(|open| open.borrow_mut().insert(hwnd)) {
        return;
    }

    initialize_registry(settings);
    let manager = Rc::new(Manager {
        hwnd,
        toolbar_window: if let EntryPoint::Toolbar(wid) = entry {
            Some(wid)
        } else {
            None
        },
        block_ads: settings.block_ads,
        setup_reading: matches!(entry, EntryPoint::Reading),
        profile_dir: context.profile_dir.to_owned(),
        core: context.core.clone(),
        frankerfacez_chat: context.frankerfacez_chat,
        inventory: inventory.to_vec(),
        post: post.clone(),
        open_url,
        shortcut_settings: shortcut_snapshot(settings),
        extension_pins: settings.extension_pins.clone(),
    });
    post(Box::new(move || {
        if unsafe { IsWindow(hwnd) } != 0 {
            match entry {
                EntryPoint::Reading => {
                    manager.reading();
                }
                EntryPoint::Manager | EntryPoint::Toolbar(_) => manager.refresh(),
                EntryPoint::ActionPicker(scope) => manager.refresh_actions(scope),
                EntryPoint::Pinned(id) => manager.open_pin(id),
            }
        }
    }));
}

fn initialize_registry(settings: &model::Settings) {
    PAGE_REGISTRY.with(|registry| {
        registry.borrow_mut().get_or_insert_with(|| {
            settings
                .extension_pages
                .iter()
                .filter(|(id, _)| valid_id(id))
                .map(|(id, stored)| (id.clone(), Pages::restore(stored)))
                .collect()
        });
    });
}

fn shortcut_snapshot(settings: &model::Settings) -> model::Settings {
    model::Settings {
        shortcuts: settings.shortcuts.clone(),
        ..model::Settings::default()
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'a'..=b'p'))
}

fn remember_pages(id: String, pages: Option<Pages>) {
    if !valid_id(&id) {
        return;
    }
    window::close_for(&id);
    PAGE_REGISTRY.with(|registry| {
        let mut all = registry.borrow_mut();
        let known = all.get_or_insert_with(HashMap::new);
        if let Some(pages) = &pages {
            known.insert(id.clone(), pages.clone());
        } else {
            known.remove(&id);
        }
    });
    crate::queue(crate::Msg::ExtensionPages(id, pages));
}

fn reviewed_pages(item: &Item) -> Option<Pages> {
    if !item.enabled || item.is_runtime_component() {
        return None;
    }
    PAGE_REGISTRY.with(|registry| registry.borrow().as_ref()?.get(&item.id).cloned())
}

fn password_manager_action_unavailable(items: &[Item]) -> &'static str {
    let mut candidates = items
        .iter()
        .filter(|item| extensions::is_password_manager_candidate(item));
    let Some(first) = candidates.next() else {
        return "This profile has no recognized password manager extensions. \
                Open Extensions to review and install a package with an action page.";
    };
    if first.enabled || candidates.any(|item| item.enabled) {
        "The enabled password manager extensions have no reviewed action page available. \
         Open Extensions to review the package and check whether it provides an action page."
    } else {
        "The password manager extensions in this profile are disabled. \
         Open Extensions to review and enable the one you trust."
    }
}

enum RefreshTarget {
    Installed(String),
    Changed {
        id: String,
        expected_enabled: Option<bool>,
    },
}

#[derive(Clone, Copy)]
enum ManagerAction {
    Manage(usize),
    InstallZip,
    Install,
    Review,
    Inventory,
    Bitwarden,
    Components,
    Support,
    Refresh,
}

impl ManagerAction {
    fn icon(self) -> ChoiceIcon {
        match self {
            Self::Manage(_) | Self::Components => ChoiceIcon::Extension,
            Self::Install | Self::InstallZip => ChoiceIcon::Add,
            Self::Review => ChoiceIcon::Folder,
            Self::Inventory => ChoiceIcon::Page,
            Self::Bitwarden => ChoiceIcon::Lock,
            Self::Support => ChoiceIcon::Info,
            Self::Refresh => ChoiceIcon::Reload,
        }
    }
}

#[derive(Clone, Copy)]
enum ExtensionAction {
    OpenPage(PageKind),
    SetPin(bool),
    ControlCenter,
    CopyChatEmote,
    Details,
    Review,
    ChangeState,
    Remove,
}

/// The toolbar only lists user-installed items. Component inventory, diagnostics
/// and developer tools remain available through the Settings page.
pub(crate) fn toolbar(
    hwnd: HWND,
    wid: u64,
    block_ads: bool,
    installed: &[Item],
    manager: Option<&Rc<Manager>>,
    open_url: &OpenUrl,
) {
    let mut rows = vec![format!(
        "Block ads  ·  {}",
        if block_ads { "On" } else { "Off" }
    )];
    let mut icons = vec![ChoiceIcon::Shield(block_ads)];
    rows.extend(extension_choice_labels(installed.iter(), true));
    icons.extend(
        installed
            .iter()
            .map(|item| ChoiceIcon::Installed(item.enabled)),
    );
    rows.extend(["Manage extensions".into(), "Get extensions".into()]);
    icons.extend([ChoiceIcon::Settings, ChoiceIcon::Download]);
    loop {
        let picked = crate::frame::with_action_flyout(hwnd, Action::Extensions, || {
            dialog::choose_with_icons(hwnd, "Extensions", "", &rows, None, &icons)
        });
        match picked {
            Some(0) => crate::queue(crate::Msg::ToggleAds(wid)),
            Some(i) if i <= installed.len() => {
                if !manager.is_some_and(|m| m.manage(&installed[i - 1])) {
                    continue;
                }
            }
            Some(i) if i == installed.len() + 1 => crate::queue(crate::Msg::ExtensionSettings(wid)),
            Some(_) => {
                let mut choices = vec![
                    "uBlock Origin Lite  ·  Chromium ZIP".into(),
                    "Dark Reader  ·  Chrome MV3 ZIP".into(),
                    if manager.is_some() {
                        "Install from ZIP…"
                    } else {
                        "Enable extensions in Settings"
                    }
                    .into(),
                ];
                let mut icons = vec![
                    ChoiceIcon::Extension,
                    ChoiceIcon::Extension,
                    ChoiceIcon::Add,
                ];
                if manager.is_some() {
                    choices.push("Install or update from folder…".into());
                    icons.push(ChoiceIcon::Folder);
                }
                let reading_choice = choices.len();
                choices.extend([
                    "Astra Reading Time  ·  Included".into(),
                    "Back to extensions".into(),
                ]);
                icons.extend([ChoiceIcon::Extension, ChoiceIcon::Back]);
                match crate::frame::with_action_flyout(hwnd, Action::Extensions, || {
                    dialog::choose_with_icons(hwnd, "Get extensions",
                        "Download a trusted publisher’s extension ZIP, then choose Install from ZIP to review its permissions.",
                        &choices, None, &icons)
                }) {
                    Some(0) => {
                        open_url("https://github.com/uBlockOrigin/uBOL-home/releases/latest")
                    }
                    Some(1) => open_url("https://github.com/darkreader/darkreader/releases/latest"),
                    Some(2) => {
                        if let Some(m) = manager {
                            if !m.install_zip() {
                                continue;
                            }
                        } else {
                            crate::queue(crate::Msg::ExtensionSettings(wid));
                        }
                    }
                    Some(index) if index == reading_choice => {
                        if let Some(m) = manager {
                            m.reading();
                        } else {
                            crate::queue(crate::Msg::ExtensionSettings(wid));
                        }
                    }
                    Some(3) if manager.is_some() => {
                        if !manager.is_some_and(|m| m.install()) {
                            continue;
                        }
                    }
                    Some(_) => continue,
                    None => {}
                }
            }
            None => {}
        }
        break;
    }
}

pub(crate) struct Manager {
    setup_reading: bool,
    profile_dir: std::path::PathBuf,
    toolbar_window: Option<u64>,
    block_ads: bool,
    hwnd: HWND,
    core: ICoreWebView2,
    frankerfacez_chat: Option<FrankerFaceZChat>,
    inventory: Vec<String>,
    post: Post,
    open_url: OpenUrl,
    shortcut_settings: model::Settings,
    extension_pins: Vec<String>,
}

impl Drop for Manager {
    fn drop(&mut self) {
        let _ = OPEN_MANAGERS.try_with(|open| open.borrow_mut().remove(&self.hwnd));
    }
}

impl Manager {
    fn open_pin(self: Rc<Self>, id: [u8; 32]) {
        extensions::list(
            &self.core,
            self.defer(move |manager, result: Result<Vec<Item>, String>| {
                let opened = result.and_then(|items| {
                    pins::report_inventory(&items);
                    let item = items.iter().find(|item| item.id.as_bytes() == id);
                    let (item, pages) = item
                        .and_then(|item| Some((item, reviewed_pages(item)?)))
                        .filter(|(_, pages)| pages.has(PageKind::Popup))
                        .ok_or_else(|| {
                            "This extension has no available reviewed action page.".to_owned()
                        })?;
                    window::open(
                        manager.hwnd,
                        &manager.core,
                        item,
                        &pages,
                        PageKind::Popup,
                        Rc::clone(&manager.post),
                    )
                });
                if let Err(error) = opened {
                    dialog::info(manager.hwnd, "Extension action unavailable", &error);
                }
            }),
        );
    }

    fn refresh_actions(self: Rc<Self>, scope: ActionScope) {
        extensions::list(
            &self.core,
            self.defer(move |manager, result| manager.choose_action(scope, result)),
        );
    }

    fn choose_action(self: Rc<Self>, scope: ActionScope, result: Result<Vec<Item>, String>) {
        let items = match result {
            Ok(items) => items,
            Err(error) => {
                dialog::info(self.hwnd, "Could not list extension actions", &error);
                return;
            }
        };
        let mut actions = items
            .iter()
            .filter(|item| {
                scope == ActionScope::All || extensions::is_password_manager_candidate(item)
            })
            .filter_map(|item| {
                let pages = reviewed_pages(item)?;
                let url = pages.extension_url(&item.id, PageKind::Popup)?;
                Some((item, url))
            })
            .collect::<Vec<_>>();
        actions.sort_by(|(a, _), (b, _)| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        if actions.is_empty() {
            let (title, detail) = match scope {
                ActionScope::All => (
                    "No extension actions available",
                    "Open Extensions to install or enable an extension with a reviewed action page.",
                ),
                ActionScope::PasswordManagers => (
                    "No password manager actions available",
                    password_manager_action_unavailable(&items),
                ),
            };
            dialog::info(self.hwnd, title, detail);
            return;
        }
        let title = match scope {
            ActionScope::All => "Open extension action",
            ActionScope::PasswordManagers => "Open password manager extension",
        };

        let choices = extension_choice_labels(actions.iter().map(|(item, _)| *item), false);
        let Some((item, selected_url)) =
            dialog::choose(self.hwnd, title, &choices).and_then(|index| actions.get(index))
        else {
            return;
        };
        if unsafe { IsWindow(self.hwnd) } == 0 {
            return;
        }
        // Another browser window could update or remove the package while
        // the picker is open. Use the current review and verify its address.
        let result = reviewed_pages(item)
            .filter(|pages| {
                pages.extension_url(&item.id, PageKind::Popup).as_ref() == Some(selected_url)
            })
            .ok_or_else(|| "The selected action page changed. Open the picker again.".to_owned())
            .and_then(|pages| {
                window::open(
                    self.hwnd,
                    &self.core,
                    item,
                    &pages,
                    PageKind::Popup,
                    Rc::clone(&self.post),
                )
            });
        if let Err(error) = result {
            dialog::info(self.hwnd, "Extension action unavailable", &error);
        }
    }

    fn refresh(self: Rc<Self>) {
        self.refresh_for(None);
    }

    fn refresh_for(self: Rc<Self>, target: Option<RefreshTarget>) {
        extensions::list(
            &self.core,
            self.defer(move |manager, items| manager.show_list(items, target)),
        );
    }

    fn show_list(self: Rc<Self>, result: Result<Vec<Item>, String>, target: Option<RefreshTarget>) {
        let mut items = match result {
            Ok(items) => items,
            Err(error) => {
                review_only(
                    self.hwnd,
                    &self.inventory,
                    Err(&error),
                    self.open_url.as_ref(),
                    &self.shortcut_settings,
                );
                return;
            }
        };
        pins::report_inventory(&items);
        if let Some(RefreshTarget::Installed(id)) = &target {
            if let Some(item) = items.iter().find(|item| item.id == *id) {
                if self.manage(item) {
                    return;
                }
            } else {
                dialog::info(
                    self.hwnd,
                    "Extension missing from the refreshed list",
                    &format!(
                        "WebView2 returned extension ID {}, but the refreshed profile list did not include it.",
                        display(id),
                    ),
                );
            }
        }
        items.sort_by(|a, b| {
            a.is_runtime_component()
                .cmp(&b.is_runtime_component())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });

        let installed_count = items
            .iter()
            .take_while(|item| !item.is_runtime_component())
            .count();
        let (installed, components) = items.split_at(installed_count);
        if let Some(wid) = self.toolbar_window {
            toolbar(
                self.hwnd,
                wid,
                self.block_ads,
                installed,
                Some(&self),
                &self.open_url,
            );
            return;
        }
        let mut choices = extension_choice_labels(installed.iter(), true);
        let mut actions = (0..installed_count)
            .map(ManagerAction::Manage)
            .collect::<Vec<_>>();
        let mut push = |label: String, action| {
            choices.push(label);
            actions.push(action);
        };
        push("Install from ZIP…".into(), ManagerAction::InstallZip);
        push(
            "Install or update from folder…".into(),
            ManagerAction::Install,
        );
        push("Review folder permissions…".into(), ManagerAction::Review);
        if !self.inventory.is_empty() {
            push(inventory_label(&self.inventory), ManagerAction::Inventory);
        }
        if !components.is_empty() {
            push(
                format!("WebView2 components  ·  {}", components.len()),
                ManagerAction::Components,
            );
        }
        push(BITWARDEN_VAULT_CHOICE.into(), ManagerAction::Bitwarden);
        push(
            "Installation help and runtime status".into(),
            ManagerAction::Support,
        );
        push("Refresh list".into(), ManagerAction::Refresh);
        let icons = actions
            .iter()
            .copied()
            .map(ManagerAction::icon)
            .collect::<Vec<_>>();
        let title = if installed.is_empty() {
            "Extensions · None installed"
        } else {
            "Extensions"
        };

        let mut initial_selection = match target {
            Some(RefreshTarget::Changed {
                id,
                expected_enabled,
            }) => {
                let index = installed.iter().position(|item| item.id == id);
                if let Some(expected) = expected_enabled {
                    match index.map(|index| &installed[index]) {
                        Some(item) if item.enabled != expected => dialog::info(
                            self.hwnd,
                            "Extension state needs attention",
                            &format!(
                                "Requested state for {} · {}\nRefreshed profile state · {}",
                                display(&item.name),
                                state_label(expected),
                                state_label(item.enabled),
                            ),
                        ),
                        None => dialog::info(
                            self.hwnd,
                            "Extension missing from the refreshed list",
                            &format!(
                                "The refreshed profile list does not include extension ID {}.",
                                display(&id),
                            ),
                        ),
                        _ => {}
                    }
                }
                index
            }
            _ => None,
        };
        while let Some(choice) =
            crate::frame::with_action_flyout(self.hwnd, Action::Extensions, || {
                dialog::choose_with_icons(self.hwnd, title, "", &choices, initial_selection, &icons)
            })
        {
            let Some(action) = actions.get(choice).copied() else {
                break;
            };
            initial_selection = Some(choice);
            let pending = match action {
                ManagerAction::Manage(index) => self.manage(&installed[index]),
                ManagerAction::InstallZip => self.install_zip(),
                ManagerAction::Install => self.install(),
                ManagerAction::Review => {
                    review_folder(self.hwnd, None, &self.shortcut_settings);
                    false
                }
                ManagerAction::Support => {
                    self.show_status(&items);
                    false
                }
                ManagerAction::Refresh => {
                    self.clone().refresh();
                    return;
                }
                ManagerAction::Bitwarden => open_bitwarden_vault(self.hwnd, self.open_url.as_ref()),
                ManagerAction::Inventory => {
                    show_inventory(self.hwnd, &self.inventory);
                    false
                }
                ManagerAction::Components => {
                    let labels = extension_choice_labels(components.iter(), false);
                    if let Some(component) =
                        dialog::choose(self.hwnd, "WebView2 components", &labels)
                            .and_then(|index| components.get(index))
                    {
                        self.manage(component);
                    }
                    false
                }
            };
            if pending {
                return;
            }
        }
    }

    fn show_status(&self, items: &[Item]) {
        let version =
            extensions::runtime_version(&self.core).unwrap_or_else(|| "version unavailable".into());
        let mut enabled = 0;
        let mut disabled = 0;
        for item in items.iter().filter(|item| !item.is_runtime_component()) {
            if item.enabled {
                enabled += 1;
            } else {
                disabled += 1;
            }
        }
        dialog::report(self.hwnd, "WebView2 extension support", &format!(
            "WebView2 {}\nThis profile reported {enabled} enabled and {disabled} disabled add-ons. Built-in components are listed separately.\n\n\
             Select a trusted publisher’s Manifest V3 ZIP or an unpacked folder containing manifest.json. Astra keeps the unpacked copy of a ZIP in this profile. Keep manually selected folders available. To update, review and install the new build manually. The same ID replaces the existing installation.\n\n\
             Chrome Web Store and Edge Add-ons installs, CRX files and automatic updates are unavailable here.\n\n\
             Choose an enabled extension to open its registered settings or action page in a separate window. Use Pin to toolbar for quick access to its reviewed action page. Review and reinstall its unpacked folder to register supported pages if they are missing. Some extension features still need different browser APIs or active-tab access.\n\n\
             The profile reports which extensions are enabled. Folder review shows declared permissions. Current grants, site behavior, native messaging and individual API support are unavailable in this status report.",
            display(&version)
        ));
    }

    fn install_zip(self: &Rc<Self>) -> bool {
        let Some(source) = dialog::open_extension_zip(self.hwnd) else {
            return false;
        };
        let package = match archive::unpack(&source, &self.profile_dir) {
            Ok(package) => package,
            Err(error) => {
                dialog::info(self.hwnd, "Could not open the extension ZIP", &error);
                return false;
            }
        };
        let folder = package.folder().to_owned();
        self.install_package(&folder, Some((source.as_path(), package)))
    }

    fn install(self: &Rc<Self>) -> bool {
        let Some(folder) = dialog::folder(self.hwnd) else {
            return false;
        };
        self.install_folder(folder)
    }

    fn reading(self: &Rc<Self>) {
        match crate::profiles::reading_bundle(&self.profile_dir) {
            Ok(folder) => {
                self.install_folder(folder);
            }
            Err(e) => dialog::info(self.hwnd, "Reading Time", &e),
        }
    }

    fn install_folder(self: &Rc<Self>, folder: std::path::PathBuf) -> bool {
        self.install_package(&folder, None)
    }

    fn install_package(
        self: &Rc<Self>,
        folder: &Path,
        archive: Option<(&Path, archive::Package)>,
    ) -> bool {
        let Some(summary) = review(self.hwnd, folder, None, &self.shortcut_settings) else {
            return false;
        };
        let source = archive.as_ref().map_or_else(String::new, |(source, _)| {
            format!(
                "ZIP archive\n{}\nAstra keeps the unpacked copy in this profile.\n\n",
                display(&source.to_string_lossy())
            )
        });
        let prompt = format!(
            "Installation enables this extension immediately and replaces any copy with the same ID. \
             Changes to the folder can cause WebView2 to remove it.\n\n\
             {source}Folder\n{}\n\n{summary}",
            display(&folder.to_string_lossy()),
        );
        if !dialog::confirm(self.hwnd, "Install and enable this extension?", &prompt) {
            return false;
        }

        let completed = self.defer(Self::after_install);
        let package = archive.map(|(_, package)| package);
        extensions::add_reviewed_with_pages(
            &self.core,
            folder,
            &summary,
            Some(&self.shortcut_settings),
            move |result| {
                if result.is_ok() {
                    if let Some(package) = package {
                        package.keep();
                    }
                }
                completed(result);
            },
        );
        true
    }

    fn after_install(self: Rc<Self>, result: Result<Option<(String, Pages)>, String>) {
        match result {
            Ok(Some((id, pages))) => {
                remember_pages(id.clone(), Some(pages));
                if !self.setup_reading {
                    self.refresh_for(Some(RefreshTarget::Installed(id)));
                }
            }
            Ok(None) => {
                dialog::info(
                    self.hwnd,
                    "Extension ID unavailable",
                    "WebView2 accepted the installation. Check the refreshed profile list for its current state.",
                );
                self.refresh();
            }
            Err(error) => {
                dialog::info(self.hwnd, "Could not install the extension", &error);
                self.refresh();
            }
        }
    }

    fn manage(self: &Rc<Self>, item: &Item) -> bool {
        let name = extension_name(item);
        let id = display(&item.id);
        let pages = reviewed_pages(item);
        let popup_needs_review = pages.as_ref().is_some_and(Pages::popup_needs_review);
        let details = format!(
            "{}\n{}\n\nExtension ID\n{id}",
            display(&item.name),
            state_label(item.enabled)
        );
        if item.is_runtime_component() {
            dialog::info(
                self.hwnd,
                "WebView2 component",
                &format!("{details}\n\nWebView2 manages this built-in component."),
            );
            return false;
        }

        let password_manager = extensions::is_password_manager_candidate(item);
        let mut choices = Vec::new();
        let mut actions = Vec::new();
        let mut push = |label: &str, action| {
            choices.push(label.to_owned());
            actions.push(action);
        };
        if let Some(pages) = &pages {
            for (kind, label) in [
                (PageKind::Popup, "Open action page"),
                (PageKind::Options, "Open extension settings"),
            ] {
                if pages.has(kind) {
                    push(label, ExtensionAction::OpenPage(kind));
                }
            }
        }
        if self.extension_pins.contains(&item.id) {
            push("Unpin from toolbar", ExtensionAction::SetPin(false));
        } else if pages
            .as_ref()
            .is_some_and(|pages| pages.has(PageKind::Popup))
        {
            push("Pin to toolbar", ExtensionAction::SetPin(true));
        }
        if offers_frankerfacez_control_center(&item.name, item.enabled) {
            push(
                "Open Control Center on Twitch…",
                ExtensionAction::ControlCenter,
            );
        }
        if self.can_copy_frankerfacez_chat(item) {
            push(frankerfacez_chat::CHOICE, ExtensionAction::CopyChatEmote);
        }
        let detail_label = if popup_needs_review {
            "Extension details  ·  Action page needs review"
        } else if password_manager {
            "Password manager details"
        } else {
            "Extension details"
        };
        push(detail_label, ExtensionAction::Details);
        push("Compare with a local folder…", ExtensionAction::Review);
        push(
            if item.enabled {
                "Disable extension"
            } else {
                "Enable extension…"
            },
            ExtensionAction::ChangeState,
        );
        push("Remove extension…", ExtensionAction::Remove);
        let title = format!("\u{2068}{name}\u{2069} · {}", state_label(item.enabled));

        let mut selection = None;
        while let Some(choice) =
            dialog::choose_with_selection(self.hwnd, &title, &choices, selection)
        {
            let Some(action) = actions.get(choice).copied() else {
                break;
            };
            selection = Some(choice);
            match action {
                ExtensionAction::SetPin(pin) => {
                    if let Ok(id) = item.id.as_bytes().try_into() {
                        self.set_pin(id, pin);
                        return true;
                    }
                }
                ExtensionAction::Details => {
                    let pages = extension_page_status(item.enabled, pages.as_ref());
                    let report = format!(
                        "{details}\n\nAstra extension pages\n{pages}\n\nPermissions\n\
                         WebView2 does not expose current API or site grants here. \
                         Compare a local folder to inspect its declared permissions."
                    );
                    if password_manager {
                        self.password_manager_details(&report);
                    } else {
                        dialog::report(self.hwnd, "Extension details", &report);
                    }
                }
                ExtensionAction::ChangeState => {
                    if !item.enabled
                        && !dialog::confirm(
                            self.hwnd,
                            "Enable this extension?",
                            &format!(
                                "{details}\n\nThe extension can immediately run on the sites it can access."
                            ),
                        )
                    {
                        continue;
                    }
                    if item.enabled {
                        window::close_for(&item.id);
                    }
                    let enabled = !item.enabled;
                    item.enable(enabled, self.after_change(item.id.clone(), enabled));
                    return true;
                }
                ExtensionAction::Review => review_folder(self.hwnd, Some(&item.id), &self.shortcut_settings),
                ExtensionAction::Remove => {
                    if dialog::confirm(
                        self.hwnd,
                        "Remove this extension?",
                        &format!(
                            "{details}\n\nThe extension will stop running in all open tabs in this profile."
                        ),
                    ) {
                        let id = item.id.clone();
                        window::close_for(&id);
                        item.remove(self.defer(move |manager, result| {
                            match result {
                                Ok(()) => remember_pages(id, None),
                                Err(error) => dialog::info(manager.hwnd, "Could not remove the extension", &error),
                            }
                            manager.refresh();
                        }));
                        return true;
                    }
                }
                ExtensionAction::ControlCenter => {
                    if self.open_frankerfacez_control_center(&item.id) {
                        return true;
                    }
                }
                ExtensionAction::CopyChatEmote => {
                    self.copy_frankerfacez_chat(item.id.clone());
                    return true;
                }
                ExtensionAction::OpenPage(kind) => {
                    let Some(pages) = reviewed_pages(item) else { break };
                    match window::open(self.hwnd, &self.core, item, &pages, kind, Rc::clone(&self.post)) {
                        Ok(()) => return true,
                        Err(error) => dialog::info(self.hwnd, "Extension page unavailable", &error),
                    }
                }
            }
        }
        false
    }

    fn set_pin(self: &Rc<Self>, id: [u8; 32], pin: bool) {
        if !pin {
            crate::queue(crate::Msg::ExtensionPin(id, None));
            return;
        }
        extensions::list(
            &self.core,
            self.defer(move |manager, result: Result<Vec<Item>, String>| {
                let pin = result.and_then(|items| {
                    items
                        .iter()
                        .find(|item| item.id.as_bytes() == id)
                        .and_then(pins::reviewed_pin)
                        .ok_or_else(|| {
                            "This extension no longer has an available reviewed action page."
                                .to_owned()
                        })
                });
                match pin {
                    Ok(pin) => crate::queue(crate::Msg::ExtensionPin(pin.id, Some(pin.name))),
                    Err(error) => dialog::info(manager.hwnd, "Could not pin extension", &error),
                }
            }),
        );
    }

    fn open_frankerfacez_control_center(self: &Rc<Self>, id: &str) -> bool {
        const TITLE: &str = "Open FrankerFaceZ Control Center on Twitch?";
        if !dialog::confirm(
            self.hwnd,
            TITLE,
            &format!(
                "Open {FRANKERFACEZ_CONTROL_CENTER} in a new tab?\n\n\
                 Twitch can use this profile’s existing sign-in. FrankerFaceZ supplies the Control Center on the page."
            ),
        ) {
            return false;
        }

        // The manager's original inventory can change while the dialog is open.
        let id = id.to_owned();
        extensions::list(
            &self.core,
            self.defer(
                move |manager, result: Result<Vec<Item>, String>| match result {
                    Ok(items)
                        if items.iter().any(|item| {
                            item.id == id
                                && !item.is_runtime_component()
                                && offers_frankerfacez_control_center(&item.name, item.enabled)
                        }) =>
                    {
                        (manager.open_url)(FRANKERFACEZ_CONTROL_CENTER);
                    }
                    Ok(_) => dialog::info(
                        manager.hwnd,
                        "FrankerFaceZ unavailable",
                        "The selected extension is no longer enabled in this profile.",
                    ),
                    Err(error) => dialog::info(manager.hwnd, "Could not check extensions", &error),
                },
            ),
        );
        true
    }

    fn password_manager_details(&self, details: &str) {
        let autofill = extensions::browser_autofill(&self.core).map_or_else(
            || "Built-in password autosave and general autofill status unavailable".into(),
            |state| {
                format!(
                    "Built-in password autosave · {}\nBuilt-in general autofill · {}",
                    state_label(state.password_autosave),
                    state_label(state.general_autofill),
                )
            },
        );
        dialog::report(
            self.hwnd,
            "Password manager details",
            &format!(
                "{details}\n\nWebView2 profile preferences\n{autofill}\n\n\
                 Verify the publisher independently. Review the local package for declared settings, shortcuts and permissions. \
                 Vault access, locking and site autofill require separate verification."
            ),
        );
    }

    fn after_change(
        self: &Rc<Self>,
        id: String,
        enabled: bool,
    ) -> impl FnOnce(Result<(), String>) + 'static {
        self.defer(move |manager, result| {
            let expected_enabled = match result {
                Ok(()) => Some(enabled),
                Err(error) => {
                    dialog::info(manager.hwnd, "Could not change the extension state", &error);
                    None
                }
            };
            manager.refresh_for(Some(RefreshTarget::Changed {
                id,
                expected_enabled,
            }));
        })
    }

    fn defer<T: 'static>(
        self: &Rc<Self>,
        callback: impl FnOnce(Rc<Self>, Result<T, String>) + 'static,
    ) -> impl FnOnce(Result<T, String>) + 'static {
        let manager = self.clone();
        let post = self.post.clone();
        move |result| {
            // WebView2 event and COM completion handlers must return before modal UI runs.
            post(Box::new(move || {
                if unsafe { IsWindow(manager.hwnd) } != 0 {
                    callback(manager, result);
                }
            }));
        }
    }
}

// The publisher's popout entry point in avalon.js opens its Control Center.
const FRANKERFACEZ_CONTROL_CENTER: &str = "https://twitch.tv/popout/frankerfacez/chat?ffz-settings";

fn offers_frankerfacez_control_center(name: &str, enabled: bool) -> bool {
    // The display name only suggests a shortcut. The destination is fixed and
    // independent of the package, the active page and the installed ID.
    enabled && name == "FrankerFaceZ"
}

fn review_only(
    hwnd: HWND,
    inventory: &[String],
    source: Result<u64, &str>,
    open_url: &dyn Fn(&'static str),
    shortcut_settings: &model::Settings,
) {
    enum ReviewAction {
        Settings(u64),
        Folder,
        Vault,
        Inventory,
        ListError,
    }

    let (title, description) = if source.is_err() {
        (
            "Extensions",
            "Astra couldn’t read the installed extensions for this profile.",
        )
    } else {
        (
            "Extensions · Off",
            "Enable extensions in Settings, then restart Astra.",
        )
    };
    let mut rows = Vec::new();
    if let Ok(window) = source {
        rows.push(("Extension settings…".into(), ReviewAction::Settings(window)));
    }
    rows.extend([
        ("Review folder permissions…".into(), ReviewAction::Folder),
        (BITWARDEN_VAULT_CHOICE.into(), ReviewAction::Vault),
    ]);
    if !inventory.is_empty() {
        rows.push((inventory_label(inventory), ReviewAction::Inventory));
    }
    if source.is_err() {
        rows.push(("WebView2 error details".into(), ReviewAction::ListError));
    }
    let (choices, actions): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
    let icons = actions
        .iter()
        .map(|action| match action {
            ReviewAction::Settings(_) => ChoiceIcon::Settings,
            ReviewAction::Folder => ChoiceIcon::Folder,
            ReviewAction::Vault => ChoiceIcon::Lock,
            ReviewAction::Inventory => ChoiceIcon::Page,
            ReviewAction::ListError => ChoiceIcon::Warning,
        })
        .collect::<Vec<_>>();

    while let Some(index) = crate::frame::with_action_flyout(hwnd, Action::Extensions, || {
        dialog::choose_with_icons(hwnd, title, description, &choices, None, &icons)
    }) {
        match actions.get(index) {
            Some(ReviewAction::Settings(window)) => {
                crate::queue(crate::Msg::ExtensionSettings(*window));
                return;
            }
            Some(ReviewAction::Folder) => review_folder(hwnd, None, shortcut_settings),
            Some(ReviewAction::Vault) => {
                if open_bitwarden_vault(hwnd, open_url) {
                    return;
                }
            }
            Some(ReviewAction::Inventory) => {
                show_inventory(hwnd, inventory);
            }
            Some(ReviewAction::ListError) => {
                if let Err(error) = source {
                    dialog::info(hwnd, "Could not list extensions", error);
                }
            }
            None => break,
        }
    }
}

fn inventory_label(inventory: &[String]) -> String {
    format!("Imported extension inventory  ·  {}", inventory.len())
}

fn extension_name(item: &Item) -> String {
    let name = display(item.name.trim());
    if name.is_empty() {
        return display(&item.id);
    }
    let mut characters = name.chars();
    let mut name = characters.by_ref().take(48).collect::<String>();
    if characters.next().is_some() {
        name.push('…');
    }
    name
}

fn extension_choice_labels<'a>(
    items: impl Iterator<Item = &'a Item>,
    include_state: bool,
) -> Vec<String> {
    let rows = items
        .map(|item| (item, extension_name(item)))
        .collect::<Vec<_>>();
    let mut name_counts = HashMap::new();
    for (_, name) in &rows {
        *name_counts.entry(name.as_str()).or_insert(0) += 1;
    }
    rows.iter()
        .map(|(item, name)| {
            let duplicate = name_counts[name.as_str()] > 1;
            let id = || display(&item.id);
            let state = state_label(item.enabled);
            let name = format!("\u{2068}{name}\u{2069}");
            match (include_state, duplicate) {
                (true, true) => format!("{name}  ·  {state} · {}", id()),
                (true, false) => format!("{name}  ·  {state}"),
                (false, true) => format!("{name}  ·  {}", id()),
                (false, false) => name,
            }
        })
        .collect()
}

fn open_bitwarden_vault(hwnd: HWND, open_url: &dyn Fn(&'static str)) -> bool {
    // These fixed origins are independent of installed extension names and manifests.
    // https://bitwarden.com/help/getting-started-webvault/
    const VAULTS: [(&str, &str); 2] = [
        (
            "United States · vault.bitwarden.com",
            "https://vault.bitwarden.com/",
        ),
        (
            "European Union · vault.bitwarden.eu",
            "https://vault.bitwarden.eu/",
        ),
    ];
    let labels = VAULTS.map(|(label, _)| label.to_owned());
    let Some((_, url)) = dialog::choose(hwnd, "Open Bitwarden cloud web vault", &labels)
        .and_then(|index| VAULTS.get(index).copied())
    else {
        return false;
    };
    open_url(url);
    true
}

fn review_folder(hwnd: HWND, installed_id: Option<&str>, shortcut_settings: &model::Settings) {
    let Some(folder) = dialog::folder(hwnd) else {
        return;
    };
    if let Some(summary) = review(hwnd, &folder, installed_id, shortcut_settings) {
        dialog::report(
            hwnd,
            "Declared permissions and compatibility",
            &format!(
                "Folder\n{}\n\nThis review reads the selected manifest.json without installing anything. \
                 The report describes declared permissions and package metadata.\n\n{summary}",
                display(&folder.to_string_lossy()),
            ),
        );
    }
}

fn review(
    hwnd: HWND,
    folder: &Path,
    installed_id: Option<&str>,
    shortcut_settings: &model::Settings,
) -> Option<String> {
    let result = match installed_id {
        Some(id) => extensions::review_against_id(folder, id, shortcut_settings),
        None => extensions::review_with_shortcuts(folder, shortcut_settings),
    };
    match result {
        Ok(summary) => Some(summary),
        Err(error) => {
            dialog::info(hwnd, "Could not review the extension", &error);
            None
        }
    }
}

fn show_inventory(hwnd: HWND, inventory: &[String]) {
    let choices = inventory
        .iter()
        .map(|entry| display(entry))
        .collect::<Vec<_>>();
    if let Some(index) = dialog::pick(hwnd, "Imported inventory · Reference only", &choices) {
        if let Some(entry) = choices.get(index) {
            dialog::info(
                hwnd,
                "Imported extension record",
                &format!("{entry}\n\nImported records describe the source browser’s extensions."),
            );
        }
    }
}

fn extension_page_status(enabled: bool, pages: Option<&Pages>) -> String {
    if !enabled {
        return "Enable the extension to open any pages registered with Astra.".into();
    }
    let registered = |kind| {
        if pages.is_some_and(|pages| pages.has(kind)) {
            "Registered"
        } else {
            "No supported page registered"
        }
    };
    let settings = registered(PageKind::Options);
    let action = if pages.is_some_and(Pages::popup_needs_review) {
        "Review and reinstall the unpacked package to reopen its action page"
    } else {
        registered(PageKind::Popup)
    };
    format!("Settings page · {settings}\nAction page · {action}")
}

fn state_label(enabled: bool) -> &'static str {
    if enabled {
        "Enabled"
    } else {
        "Disabled"
    }
}

fn display(value: &str) -> String {
    // Escape control characters and invisible formatting while preserving Windows paths.
    value.escape_debug().to_string().replace("\\\\", "\\")
}

#[cfg(test)]
#[test]
fn frankerfacez_control_center_uses_only_the_fixed_twitch_route() {
    assert!(offers_frankerfacez_control_center("FrankerFaceZ", true));
    assert!(!offers_frankerfacez_control_center("FrankerFaceZ", false));
    for name in [
        "",
        "FrankerFaceZ Extra",
        "FrankerFaceZ\u{200b}",
        "BetterTTV",
    ] {
        assert!(!offers_frankerfacez_control_center(name, true));
    }

    let url = url::Url::parse(FRANKERFACEZ_CONTROL_CENTER).unwrap();
    assert_eq!(url.scheme(), "https");
    assert_eq!(url.host_str(), Some("twitch.tv"));
    assert_eq!(url.path(), "/popout/frankerfacez/chat");
    assert_eq!(url.query(), Some("ffz-settings"));
    assert!(url.fragment().is_none());
    assert!(url.username().is_empty());
    assert!(url.password().is_none());
    assert!(url.port().is_none());
}

#[cfg(test)]
mod task_inventory_tests {
    use super::*;

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    #[test]
    fn extension_origins_use_exact_fixed_width_ids() {
        let url: Vec<u16> = format!("chrome-extension://{ID}/popup.html")
            .encode_utf16()
            .collect();
        assert_eq!(
            extension_origin_id(&url),
            Some(*b"abcdefghijklmnopabcdefghijklmnop")
        );
        for url in [
            format!("https://{ID}/popup.html"),
            format!("chrome-extension://{ID}.example/"),
            format!("chrome-extension://{ID}@example/"),
            "chrome-extension://qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq/".into(),
        ] {
            let url = url.encode_utf16().collect::<Vec<_>>();
            assert_eq!(extension_origin_id(&url), None);
        }
    }

    #[test]
    fn partial_capture_keeps_verified_matches_and_marks_missing_coverage() {
        let id = *b"abcdefghijklmnopabcdefghijklmnop";
        let capture = Ok(ExtensionFrames {
            by_id: HashMap::from([(id, BTreeMap::from([(42, 2)]))]),
            renderers: HashMap::from([(
                42,
                FrameCounts {
                    known: 2,
                    unreadable: 0,
                },
            )]),
            incomplete: true,
            ..ExtensionFrames::default()
        });
        assert_eq!(
            frame_status(&capture, ID),
            "1 matching renderer · Partial capture"
        );
        assert_eq!(
            frame_status(&capture, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            "No match in captured frames · Partial capture"
        );
        let report = frame_report(&capture, ID, &|_| None);
        assert!(report.contains("Totals cover the captured matches."));
        assert!(report.contains("PID 42 · Process counters unavailable"));
        assert_eq!(
            capture
                .map(|frames| frames.roles([ID].into_iter()))
                .unwrap_or_default(),
            HashMap::from([(42, ExtensionFrameRole::Match)])
        );
    }

    #[test]
    fn renderer_labels_describe_observed_frames_and_require_profile_matches() {
        let counts = |known, unreadable| FrameCounts { known, unreadable };
        let frames = ExtensionFrames {
            by_id: HashMap::from([
                (
                    *b"abcdefghijklmnopabcdefghijklmnop",
                    BTreeMap::from([(1, 2), (2, 1), (3, 1), (4, 1)]),
                ),
                (
                    *b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    BTreeMap::from([(4, 2)]),
                ),
                (
                    *b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    BTreeMap::from([(5, 1)]),
                ),
            ]),
            renderers: HashMap::from([
                (1, counts(2, 0)),
                (2, counts(2, 0)),
                (3, counts(1, 1)),
                (4, counts(3, 0)),
                (5, counts(1, 0)),
            ]),
            ..ExtensionFrames::default()
        };
        assert_eq!(
            frames.roles([ID, ID, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"].into_iter()),
            HashMap::from([
                (1, ExtensionFrameRole::SingleExtension),
                (2, ExtensionFrameRole::Mixed),
                (3, ExtensionFrameRole::Match),
                (4, ExtensionFrameRole::Shared),
            ])
        );
        assert_eq!(
            frames.roles([ID].into_iter())[&4],
            ExtensionFrameRole::Mixed
        );
    }
}
