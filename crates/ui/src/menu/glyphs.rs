use model::Action;

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Glyph(u16),
    Site(u64),
    ColorDot(Option<u32>),
}

pub(super) fn group_dot(color: &str) -> Icon {
    let rgb = u32::from_str_radix(color.trim().trim_start_matches('#'), 16)
        .ok()
        .filter(|value| *value <= 0xFFFFFF);
    Icon::ColorDot(rgb)
}

// Shared by Windows 11 Segoe Fluent Icons and Windows 10 Segoe MDL2 Assets.
pub(super) fn action(action: Action) -> Option<Icon> {
    use Action::*;

    Some(Icon::Glyph(match action {
        Duplicate => 0xe8c8,
        NewTab => 0xe7c3,
        NewGroup => 0xe710,
        NewWindow | Detach => 0xe78b,
        External => 0xe8a7,
        InstallSiteApp => 0xe896,
        PrivateWindow => 0xe727,
        Back | MoveLeft => 0xe72b,
        Forward | MoveRight => 0xe72a,
        Home => 0xe80f,
        History | RecentlyClosed | Reopen | ReopenWindow => 0xe81c,
        Downloads => 0xe896,
        Bookmarks => 0xe728,
        Bookmark | BookmarkGroup => 0xe734,
        SearchTabs | Find | Duplicates => 0xe721,
        Workspace | Streaming => 0xe8a9,
        Group | SavedGroups => 0xe902,
        Ungroup => 0xe738,
        EditGroup(_) => 0xe70f,
        Reload | HardReload | ZoomReset | ImageZoomReset => 0xe72c,
        Stop => 0xe71a,
        ZoomIn | ImageZoomIn => 0xe8a3,
        ZoomOut | ImageZoomOut => 0xe71f,
        Fullscreen => 0xe740,
        Split => 0xe89a,
        Vertical => 0xe90c,
        CollapseSidebar => 0xe89f,
        SidePanel => 0xe8a0,
        Compact => 0xe7ea,
        Organize => 0xe8cb,
        Print | PrintSystemDialog => 0xe749,
        SavePage | PrintToPdf => 0xe74e,
        Pin | Topmost | Float => 0xe718,
        Mute | MuteSite => 0xe74f,
        Reader => 0xe736,
        Screenshot | PreviewTab => 0xe722,
        Translate | TranslatePage | TogglePageTranslationOffers => 0xe8c1,
        PageAppearance => 0xe790,
        CopyClean => 0xe71b,
        ShareQr => 0xed14,
        PasteGo => 0xe77f,
        TaskManager => 0xe7c4,
        DevTools => 0xe756,
        GamingMode => 0xe7fc,
        Media => 0xe714,
        PlayPause | NativePlayer | ToggleAutoNativeSite => 0xe768,
        PlaybackStats => 0xe9d2,
        Pip => 0xe8a1,
        LightweightPlayer => 0xe90e,
        MoveVideoToServo => 0xe7c2,
        UnloadTab | FreeMemory => 0xe894,
        Extensions => 0xea86,
        OpenExtensionAction => 0xe7ac,
        PasswordManagers => 0xe8d7,
        GpuMemory => 0xe950,
        LeanStreaming => 0xe8be,
        CompactJavascript => 0xe943,
        WebRust2 => 0xe909,
        WebRust2Mse | WebRust2Gecko => 0xe78b,
        WebRust2MseSandboxed => 0xe8a6,
        Settings => 0xe713,
        Profiles => 0xe77b,
        SignIn => 0xe785,
        Import => 0xe8b5,
        EncryptedSync => 0xe895,
        ClearData => 0xe74d,
        Help => 0xe897,
        About | SiteInfo => 0xe946,
        CloseTab | CloseOthers | CloseRight | Exit => 0xe711,
        _ => return None,
    }))
}

pub(super) fn submenu(label: &str) -> Option<Icon> {
    Some(Icon::Glyph(match label {
        "&Tabs and workspaces" => 0xe8a9,
        "&Zoom" => 0xe71e,
        "&View" => 0xe890,
        "&Page" => 0xe8a5,
        "T&ools" => 0xe90f,
        "Move tab to &group" => 0xe902,
        "Reddit navigation" => 0xe72a,
        _ => return None,
    }))
}

pub(super) fn editing(label: &str) -> Option<Icon> {
    Some(Icon::Glyph(match label {
        "&Undo" => 0xe7a7,
        "Cu&t" => 0xe8c6,
        "&Copy" | "Copy clean &link" => 0xe8c8,
        "&Paste" | "Paste and &go" => 0xe77f,
        "&Delete" => 0xe74d,
        "Select &all" => 0xe8b3,
        _ => return None,
    }))
}
