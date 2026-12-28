use migration::{
    parse_export, read_export, ExistingData, ImportError, ImportSelection, MAX_EXPORT_BYTES,
};
use serde_json::json;
use std::collections::HashSet;
use std::io::{self, Read};

const CHROME: &[u8] =
    include_bytes!("../../../extensions/companion/test/fixtures/chrome-session.json");
const EDGE: &[u8] = include_bytes!("fixtures/edge-session.json");

#[test]
fn selected_source_windows_keep_their_workspace_and_report_excluded_items() {
    let mut export = parse_export(CHROME).unwrap();
    export.windows[0].focused = false;
    export.windows[1].focused = true;
    let selection = ImportSelection::default();
    let existing = ExistingData::default();
    let window_ids = HashSet::from([export.windows[0].id]);
    let plan = export.plan_selected_windows(selection, &existing, Some(&window_ids));
    assert_eq!(plan.windows.len(), 1);
    let retained = &plan.windows[0];
    assert_eq!(retained.id, export.windows[0].id);
    assert_eq!(retained.bounds, export.windows[0].bounds);
    assert!(retained.focused);
    assert!(retained.tabs[0].active);
    assert!(retained.tabs[0].pinned);
    assert!(retained.tabs[1].muted);
    assert_eq!(retained.tabs[1].group_id, Some(retained.groups[0].id));
    assert!(retained.groups[0].collapsed);
    assert_eq!(plan.report.deselected.windows, 1);
    assert_eq!(plan.report.deselected.tabs, 1);
    assert_eq!(plan.report.imported.bookmarks, 1);

    let plan = export.plan_selected_windows(selection, &existing, Some(&HashSet::new()));
    assert!(plan.windows.is_empty());
    assert_eq!(plan.report.deselected.windows, 2);
    assert_eq!(plan.report.deselected.tabs, 3);
    assert_eq!(plan.report.deselected.groups, 1);
    assert_eq!(plan.report.imported.bookmarks, 1);
}

#[test]
fn round_trip_preserves_chrome_window_layout_and_collections() {
    let export = parse_export(CHROME).unwrap();
    let serialized = serde_json::to_vec(&export).unwrap();
    let round_trip = parse_export(&serialized).unwrap();
    assert_eq!(round_trip, export);

    let preview = round_trip.preview();
    let plan = round_trip.plan(ImportSelection::default(), &ExistingData::default());
    assert_eq!(preview.source, "chrome");
    assert_eq!(plan.report.imported, preview.counts);
    assert_eq!(plan.windows.len(), 2);
    assert!(plan.windows[0].focused);
    assert_eq!(plan.windows[0].bounds, Some([-20, 50, 1200, 800]));
    assert!(!plan.windows[1].focused);
    let tabs = &plan.windows[0].tabs;
    assert!(tabs[0].pinned);
    assert!(tabs[0].active);
    assert_eq!(tabs[0].group_id, None);
    assert!(!tabs[1].active);
    assert!(tabs[1].muted);
    assert_eq!(tabs[1].group_id, Some(40));
    assert_eq!(tabs[1].index, 1);
    assert_eq!(plan.windows[0].groups[0].title, "Work");
    assert_eq!(plan.windows[0].groups[0].color, "#436BD7");
    assert!(plan.windows[0].groups[0].collapsed);
    assert_eq!(
        plan.bookmarks[0].children[0].children[0].title,
        "Public docs"
    );
    assert_eq!(plan.history[0].last_visit_time, 1_720_000_000_123.0);
    assert!(!plan.extensions[0].enabled);
}

#[test]
fn round_trip_preserves_edge_folders_and_collapsed_groups() {
    let export = read_export(EDGE).unwrap();
    let serialized = serde_json::to_vec(&export).unwrap();
    let round_trip = read_export(serialized.as_slice()).unwrap();
    assert_eq!(round_trip, export);

    let plan = round_trip.plan(ImportSelection::default(), &ExistingData::default());
    assert_eq!(round_trip.source, "edge");
    assert!(round_trip.preview().search_engine.is_none());
    assert!(plan.search_engine.is_none());
    assert_eq!(plan.report.imported, round_trip.preview().counts);
    assert!(plan.windows[0].groups[0].collapsed);
    assert_eq!(plan.windows[0].groups[0].color, "#9D39F3");
    assert_eq!(plan.windows[0].tabs[1].group_id, Some(5));
    assert_eq!(plan.bookmarks[1].title, "Reading list");
    assert!(plan.bookmarks[1].children.is_empty());
}

#[test]
fn ignores_non_schema_fields_throughout_session_exports() {
    let clean = read_export(CHROME).unwrap();
    let mut fixture: serde_json::Value = serde_json::from_slice(CHROME).unwrap();
    for (path, field) in [
        ("", "cookies"),
        ("", "tokens"),
        ("", "passwords"),
        ("", "encryptionKeys"),
        ("", "credentialDatabase"),
        ("/windows/0", "authentication"),
        ("/windows/0/tabs/1", "sessionStorage"),
        ("/windows/0/groups/0", "authentication"),
        ("/bookmarks/0", "authentication"),
        ("/bookmarks/0/children/0/children/0", "authentication"),
        ("/history/0", "authentication"),
        ("/extensions/0", "authentication"),
    ] {
        let object = fixture.pointer_mut(path).unwrap().as_object_mut().unwrap();
        assert!(object
            .insert(field.into(), json!({ "value": "synthetic" }))
            .is_none());
    }

    let bytes = serde_json::to_vec(&fixture).unwrap();
    let imported = read_export(bytes.as_slice()).unwrap();
    assert_eq!(imported, clean);
    assert_eq!(
        serde_json::to_value(&imported).unwrap(),
        serde_json::to_value(&clean).unwrap(),
    );
}

#[test]
fn compatible_search_engine_preferences_require_explicit_import_selection() {
    for name in ["Google", "Bing", "DuckDuckGo", "Brave", "Ecosia"] {
        let fixture = json!({ "version": 1, "source": "chrome", "searchEngine": name });
        let export = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap();
        assert_eq!(export.preview().search_engine.as_deref(), Some(name));
        assert_eq!(serde_json::to_value(&export).unwrap()["searchEngine"], name);

        let existing = ExistingData::default();
        let default_plan = export.plan(ImportSelection::default(), &existing);
        assert!(default_plan.search_engine.is_none());
        assert!(default_plan.report.search_engine.is_none());

        let selected_plan = export.plan(
            ImportSelection {
                tabs: false,
                bookmarks: false,
                history: false,
                extensions: false,
                search_engine: true,
                home_page: false,
                default_zoom_factor: false,
            },
            &existing,
        );
        assert_eq!(selected_plan.search_engine.as_deref(), Some(name));
        assert_eq!(selected_plan.report.search_engine.as_deref(), Some(name));
    }
}

#[test]
fn rejects_custom_search_engine_names_and_urls() {
    for invalid in ["", "bing", "Yahoo", "https://sensitive.example/search?q=%s"] {
        let fixture = json!({ "version": 1, "source": "edge", "searchEngine": invalid });
        let error = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap_err();
        assert_eq!(error, ImportError::InvalidStructure("search engine"));
        assert!(!error.to_string().contains("sensitive.example"));
    }
}

#[test]
fn home_page_and_default_zoom_are_independent_opt_in_preferences() {
    let fixture = json!({
        "version": 1,
        "source": "chrome",
        "homePage": "https://EXAMPLE.ORG:443/start?mode=full#intro",
        "defaultZoomFactor": 1.25
    });
    let export = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap();
    let preview = export.preview();
    let expected_url = Some("https://example.org/start?mode=full#intro");
    assert_eq!(preview.home_page.as_deref(), expected_url);
    assert_eq!(preview.default_zoom_factor, Some(1.25));
    let serialized = serde_json::to_value(&export).unwrap();
    assert_eq!(serialized["homePage"], fixture["homePage"]);
    assert_eq!(
        serialized["defaultZoomFactor"],
        fixture["defaultZoomFactor"]
    );

    let existing = ExistingData::default();
    let default_plan = export.plan(ImportSelection::default(), &existing);
    assert!(default_plan.home_page.is_none());
    assert!(default_plan.report.home_page.is_none());
    assert!(default_plan.default_zoom_factor.is_none());
    assert!(default_plan.report.default_zoom_factor.is_none());

    let home_page_plan = export.plan(
        ImportSelection {
            home_page: true,
            ..ImportSelection::default()
        },
        &existing,
    );
    assert_eq!(home_page_plan.home_page.as_deref(), expected_url);
    assert_eq!(home_page_plan.report.home_page.as_deref(), expected_url);
    assert!(home_page_plan.default_zoom_factor.is_none());
    assert!(home_page_plan.report.default_zoom_factor.is_none());
    assert!(!format!("{export:?} {:?}", home_page_plan.report).contains("example.org"));

    let zoom_plan = export.plan(
        ImportSelection {
            default_zoom_factor: true,
            ..ImportSelection::default()
        },
        &existing,
    );
    assert!(zoom_plan.home_page.is_none());
    assert!(zoom_plan.report.home_page.is_none());
    assert_eq!(zoom_plan.default_zoom_factor, Some(1.25));
    assert_eq!(zoom_plan.report.default_zoom_factor, Some(1.25));
}

#[test]
fn exports_without_optional_preferences_support_explicit_selection() {
    let export = parse_export(EDGE).unwrap();
    let serialized = serde_json::to_value(&export).unwrap();
    assert!(serialized.get("homePage").is_none());
    assert!(serialized.get("defaultZoomFactor").is_none());
    let preview = export.preview();
    assert!(preview.home_page.is_none());
    assert!(preview.default_zoom_factor.is_none());

    let plan = export.plan(
        ImportSelection {
            home_page: true,
            default_zoom_factor: true,
            ..ImportSelection::default()
        },
        &ExistingData::default(),
    );
    assert!(plan.home_page.is_none());
    assert!(plan.report.home_page.is_none());
    assert!(plan.default_zoom_factor.is_none());
    assert!(plan.report.default_zoom_factor.is_none());
}

#[test]
fn rejects_unsafe_home_pages() {
    for url in [
        "",
        "about:blank",
        "file:///sensitive",
        "https:///sensitive.example/",
        "//sensitive.example/",
        "https://user:password@sensitive.example/",
        "https://@sensitive.example/",
        "https://sensitive.example/?%61ccess_token=secret",
        "https://sensitive.example/#/sign-in?id_token=secret",
    ] {
        let fixture = json!({ "version": 1, "source": "edge", "homePage": url });
        let error = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap_err();
        assert_eq!(error, ImportError::InvalidStructure("home page"));
        assert!(!error.to_string().contains("sensitive"));
    }
}

#[test]
fn validates_inclusive_default_zoom_limits() {
    for factor in [0.25, 5.0] {
        let fixture = json!({ "version": 1, "source": "edge", "defaultZoomFactor": factor });
        let export = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap();
        assert_eq!(export.preview().default_zoom_factor, Some(factor));
    }
    for factor in [0.0, 0.249, 5.001] {
        let fixture = json!({ "version": 1, "source": "edge", "defaultZoomFactor": factor });
        let error = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap_err();
        assert_eq!(error, ImportError::InvalidStructure("default zoom factor"));
    }
}

#[test]
fn rejects_duplicate_or_mistyped_preference_fields() {
    for fixture in [
        br#"{"version":1,"source":"edge","homePage":"https://example.org/","homePage":null}"#
            .as_slice(),
        br#"{"version":1,"source":"edge","defaultZoomFactor":1.25,"defaultZoomFactor":1.5}"#,
        br#"{"version":1,"source":"edge","homePage":5}"#,
        br#"{"version":1,"source":"edge","defaultZoomFactor":"1.25"}"#,
    ] {
        assert!(matches!(
            parse_export(fixture),
            Err(ImportError::MalformedJson { .. })
        ));
    }
}

#[test]
fn selection_and_merge_report_canonical_duplicates() {
    let export = parse_export(CHROME).unwrap();
    let mut existing = ExistingData::default();
    existing
        .bookmark_urls
        .insert(String::from("https://EXAMPLE.TEST:443/docs"));
    existing
        .history_urls
        .insert(String::from("https://EXAMPLE.TEST:443/previous"));
    existing
        .bookmark_folders
        .insert(vec![String::from("Bookmarks bar")]);
    let plan = export.plan(
        ImportSelection {
            tabs: false,
            bookmarks: true,
            history: true,
            extensions: false,
            search_engine: false,
            home_page: false,
            default_zoom_factor: false,
        },
        &existing,
    );

    assert!(plan.windows.is_empty());
    assert!(plan.extensions.is_empty());
    assert!(plan.history.is_empty());
    assert_eq!(plan.bookmarks[0].children.len(), 1);
    assert_eq!(plan.bookmarks[0].children[0].title, "Empty folder");
    assert_eq!(plan.report.duplicates.bookmarks, 1);
    assert_eq!(plan.report.duplicates.bookmark_folders, 2);
    assert_eq!(plan.report.imported.bookmark_folders, 1);
    assert_eq!(plan.report.duplicates.history, 1);
    assert_eq!(plan.report.deselected.windows, 2);
    assert_eq!(plan.report.deselected.tabs, 3);
    assert_eq!(plan.report.deselected.groups, 1);
    assert_eq!(plan.report.deselected.extensions, 1);
}

#[test]
fn duplicate_destination_folders_and_inventory_are_counted_once() {
    let export = parse_export(CHROME).unwrap();
    let existing = ExistingData {
        bookmark_folders: [
            vec![String::from("Bookmarks bar")],
            vec![String::from("Bookmarks bar"), String::from("Projects")],
            vec![String::from("Bookmarks bar"), String::from("Empty folder")],
        ]
        .into(),
        bookmark_urls: [String::from("https://example.test/docs")].into(),
        extension_ids: [String::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")].into(),
        ..ExistingData::default()
    };
    let plan = export.plan(ImportSelection::default(), &existing);
    assert!(plan.bookmarks.is_empty());
    assert!(plan.extensions.is_empty());
    assert_eq!(plan.report.duplicates.bookmark_folders, 3);
    assert_eq!(plan.report.duplicates.extensions, 1);
}

#[test]
fn filters_unsafe_urls_and_repairs_surviving_tab_order() {
    let fixture = json!({
        "version": 1,
        "source": "edge",
        "windows": [
            { "id": 1, "focused": true, "tabs": [
                { "id": 11, "url": "chrome://settings", "index": 0, "active": true }
            ]},
            { "id": 2, "tabs": [
                { "id": 20, "url": "https://example.net/", "index": 3 },
                { "id": 21, "url": "about:blank", "index": 1, "groupId": 99 },
                { "id": 22, "url": "https://sensitive:credential@example.net/", "index": 2, "active": true, "groupId": 3 },
                { "id": 23, "url": "https://example.net/", "index": 4 },
                { "id": 24, "url": "https:///example.org/", "index": 5 },
                { "id": 25, "url": "https://example.org/?%61ccess_token=sensitive", "index": 6 },
                { "id": 26, "url": "https://example.org/#/sign-in?id_token=sensitive", "index": 7 }
            ], "groups": [{ "id": 3, "color": "blue" }]}
        ],
        "bookmarks": [{ "url": "javascript:void(0)" }, { "url": "file:///sensitive" }],
        "history": [
            { "url": "https://example.org", "lastVisitTime": 10 },
            { "url": "https://EXAMPLE.ORG:443/", "lastVisitTime": 20 },
            { "url": "https://example.org/old", "lastVisitTime": -1 }
        ]
    });
    let export = parse_export(&serde_json::to_vec(&fixture).unwrap()).unwrap();
    let plan = export.plan(ImportSelection::default(), &ExistingData::default());
    assert_eq!(plan.windows.len(), 1);
    assert!(plan.windows[0].focused);
    assert!(plan.windows[0].groups.is_empty());
    assert_eq!(plan.windows[0].tabs[0].url, "about:blank");
    assert_eq!(plan.windows[0].tabs[0].group_id, None);
    assert!(plan.windows[0].tabs[0].active);
    assert_eq!(plan.windows[0].tabs[1].index, 1);
    assert!(!plan.windows[0].tabs[1].active);
    assert_eq!(plan.windows[0].tabs[2].url, plan.windows[0].tabs[1].url);
    assert_eq!(plan.history[0].last_visit_time, 20.0);
    assert_eq!(plan.report.unsupported.windows, 1);
    assert_eq!(plan.report.unsupported.tabs, 5);
    assert_eq!(plan.report.unsupported.groups, 1);
    assert_eq!(plan.report.unsupported.bookmarks, 2);
    assert_eq!(plan.report.unsupported.history, 1);
    assert_eq!(plan.report.duplicates.history, 1);
    assert_eq!(plan.report.detached_tab_groups, 1);
    assert!(!format!("{export:?} {:?}", plan.report).contains("sensitive"));
}

#[test]
fn errors_are_bounded_and_omit_private_payloads() {
    let oversized = io::repeat(b' ').take(MAX_EXPORT_BYTES as u64 + 32);
    assert_eq!(
        read_export(oversized),
        Err(ImportError::LimitExceeded("file size"))
    );
    assert_eq!(
        parse_export(br#"{"version": 2, "source": "chrome"}"#),
        Err(ImportError::UnsupportedVersion(2)),
    );
    let malformed = br#"{"version":1,"source":"edge","windows":[{"id":"https://sensitive.example/","tabs":[]}]}"#;
    let error = parse_export(malformed).unwrap_err();
    assert!(matches!(error, ImportError::MalformedJson { .. }));
    assert!(!error.to_string().contains("sensitive"));
    let duplicate = br#"{"version":1,"source":"chrome","windows":[{"id":1,"tabs":[{"id":2,"url":"https://example.org","index":0},{"id":2,"url":"https://example.org","index":1}]}]}"#;
    assert_eq!(
        parse_export(duplicate),
        Err(ImportError::InvalidStructure("tab IDs"))
    );

    let mut deeply_nested = json!({ "url": "https://example.org" });
    for _ in 0..33 {
        deeply_nested = json!({ "children": [deeply_nested] });
    }
    let fixture = json!({ "version": 1, "source": "chrome", "bookmarks": [deeply_nested] });
    assert_eq!(
        parse_export(&serde_json::to_vec(&fixture).unwrap()),
        Err(ImportError::LimitExceeded("bookmark depth")),
    );
}

#[test]
fn rejects_bookmark_paths_whose_expanded_size_exceeds_the_budget() {
    let folder_title = "/\\".repeat(4096);
    let bookmark = json!({ "url": "https://example.org/" });
    let mut fixture = json!({
        "version": 1,
        "source": "chrome",
        "bookmarks": [{ "title": folder_title, "children": vec![bookmark.clone(); 1023] }]
    });

    // The escaped root path costs 16 KiB on the folder and on each bookmark.
    let at_limit = serde_json::to_vec(&fixture).unwrap();
    assert!(at_limit.len() < MAX_EXPORT_BYTES / 100);
    let export = parse_export(&at_limit).unwrap();
    assert_eq!(export.preview().counts.bookmarks, 1023);

    let children = fixture["bookmarks"][0]["children"].as_array_mut().unwrap();
    children.push(bookmark);
    let over_limit = serde_json::to_vec(&fixture).unwrap();
    assert_eq!(
        parse_export(&over_limit),
        Err(ImportError::LimitExceeded("expanded bookmark paths")),
    );
}

#[test]
fn counts_empty_nested_folders_and_their_separators_in_the_path_budget() {
    let mut children = vec![json!({ "url": "https://example.org/" }); 1022];
    children.push(json!({ "title": "", "children": [] }));
    let fixture = json!({
        "version": 1,
        "source": "edge",
        "bookmarks": [{ "title": "/\\".repeat(4096), "children": children }]
    });

    assert_eq!(
        parse_export(&serde_json::to_vec(&fixture).unwrap()),
        Err(ImportError::LimitExceeded("expanded bookmark paths")),
    );
}
