//! Optional single allocator snapshot. Never export trace events or arbitrary allocator names.
use serde_json::Value;
use std::cell::Cell;
use std::io::Write;
use std::rc::Rc;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler as Done,
    DevToolsProtocolEventReceivedEventHandler as Event,
    Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2DevToolsProtocolEventReceiver},
};
use windows::core::{w, Result};

fn report(json: &str, pid: u32) -> Option<String> {
    let batch: Value = serde_json::from_str(json).ok()?;
    for event in batch["value"].as_array()? {
        if event["pid"].as_u64() != Some(pid.into()) || event["ph"] != "v" {
            continue;
        }
        let a = &event["args"]["dumps"]["allocators"];
        if !a.is_object() {
            continue;
        }
        let mut rows = Vec::new();
        // Exact names only. Detailed dumps can include URLs, pointers, and identifiers.
        for key in [
            "v8",
            "v8/main",
            "v8/main/heap/code_space",
            "v8/main/heap/code_large_object_space",
            "v8/main/heap/new_space",
            "v8/main/heap/new_large_object_space",
            "v8/main/heap/old_space",
            "v8/main/heap/large_object_space",
            "v8/main/heap/trusted_space",
            "v8/main/heap/trusted_large_object_space",
            "v8/main/malloc",
            "v8/main/global_handles",
            "v8/workers",
            "blink_gc",
            "blink_objects",
            "parkable_strings",
            "malloc",
            "malloc/allocated_objects",
            "malloc/allocated_objects/partitions",
            "malloc/metadata_fragmentation_caches",
            "malloc/partitions",
            "malloc/partitions/allocator",
            "malloc/partitions/allocator/thread_cache",
            "malloc/partitions/allocator/thread_cache/main_thread",
            "malloc/partitions/aligned",
            "malloc/partitions/original",
            "malloc/win_heap",
            "malloc/sys_malloc",
            "partition_alloc",
            "partition_alloc/allocated_objects",
            "partition_alloc/partitions",
            "partition_alloc/partitions/array_buffer",
            "partition_alloc/partitions/buffer",
            "partition_alloc/partitions/buffer/thread_cache",
            "partition_alloc/partitions/fast_malloc",
            "partition_alloc/partitions/layout",
            "web_cache",
            "web_cache/Image_resources",
            "web_cache/Script_resources",
            "web_cache/Font_resources",
            "web_cache/Code_cache",
            "web_cache/Other_resources",
            "skia",
            "skia/sk_glyph_cache",
            "skia/sk_resource_cache",
            "cc",
            "gpu",
            "media",
            "discardable",
            "shared_memory",
        ] {
            let attrs = &a[key]["attrs"];
            // The fields describe overlapping bytes. Parent and child dumps also overlap.
            let fields: &[&str] = match key {
                "malloc" => &[
                    "effective_size",
                    "size",
                    "allocated_objects_size",
                    "virtual_size",
                ],
                "malloc/partitions" | "malloc/win_heap" | "malloc/sys_malloc" => &[
                    "effective_size",
                    "size",
                    "allocated_objects_size",
                    "virtual_size",
                    "virtual_committed_size",
                    "wasted",
                ],
                "parkable_strings" => &[
                    "effective_size",
                    "size",
                    "original_size",
                    "compressed_size",
                    "savings_size",
                    "on_disk_size",
                ],
                "malloc/partitions/allocator/thread_cache"
                | "malloc/partitions/allocator/thread_cache/main_thread"
                | "partition_alloc/partitions/buffer/thread_cache" => {
                    &["effective_size", "size", "metadata_overhead"]
                }
                _ if key.starts_with("malloc/partitions/")
                    || key.starts_with("partition_alloc/partitions/") =>
                {
                    &[
                        "effective_size",
                        "size",
                        "allocated_objects_size",
                        "virtual_size",
                        "virtual_committed_size",
                        "decommittable_size",
                        "discardable_size",
                        "wasted",
                    ]
                }
                _ if key.starts_with("v8/main/heap/") || key == "v8/main/global_handles" => {
                    &["effective_size", "size", "allocated_objects_size"]
                }
                _ => &["effective_size", "size"],
            };
            for &field in fields {
                let attr = &attrs[field];
                let units = &attr["units"];
                if !units.is_null() && units != "bytes" {
                    continue;
                }
                if let Some(size) = attr["value"]
                    .as_str()
                    .and_then(|s| u64::from_str_radix(s, 16).ok())
                {
                    rows.push(format!("{key}.{field}={:.2}", size as f64 / 1048576.));
                }
            }
        }
        if !rows.is_empty() {
            return Some(rows.join(" "));
        }
    }
    None
}

pub fn sample(core: &ICoreWebView2, pid: u32) -> Result<()> {
    let view = core.clone();
    let start = Done::create(Box::new(move |status, _| {
        if status.is_err() {
            return Ok(());
        }
        let finish = view.clone();
        let dump = Done::create(Box::new(move |status, _| {
            let listeners = status.ok().and_then(|()| listen(&finish, pid).ok());
            end(&finish, listeners)
        }));
        if unsafe {
            view.CallDevToolsProtocolMethod(
                w!("Tracing.requestMemoryDump"),
                w!(r#"{"levelOfDetail":"detailed","deterministic":false}"#),
                &dump,
            )
        }
        .is_err()
        {
            end(&view, None)?;
        }
        Ok(())
    }));
    unsafe {
        core.CallDevToolsProtocolMethod(w!("Tracing.start"),w!(r#"{"categories":"-*,disabled-by-default-memory-infra","transferMode":"ReportEvents","options":"record-until-full"}"#),&start)
    }
}

fn end(core: &ICoreWebView2, listeners: Option<Rc<Listeners>>) -> Result<()> {
    let on_error = listeners.clone();
    let done = Done::create(Box::new(move |status, _| {
        if status.is_err() {
            if let Some(listeners) = on_error {
                listeners.detach();
            }
        }
        Ok(())
    }));
    let result = unsafe { core.CallDevToolsProtocolMethod(w!("Tracing.end"), w!("{}"), &done) };
    if result.is_err() {
        if let Some(listeners) = listeners {
            listeners.detach();
        }
    }
    result
}

struct Listeners {
    data: ICoreWebView2DevToolsProtocolEventReceiver,
    complete: ICoreWebView2DevToolsProtocolEventReceiver,
    data_token: Cell<Option<i64>>,
    complete_token: Cell<Option<i64>>,
}

impl Listeners {
    fn detach(&self) {
        if let Some(token) = self.data_token.take() {
            let _ = unsafe { self.data.remove_DevToolsProtocolEventReceived(token) };
        }
        if let Some(token) = self.complete_token.take() {
            let _ = unsafe { self.complete.remove_DevToolsProtocolEventReceived(token) };
        }
    }
}

fn listen(core: &ICoreWebView2, pid: u32) -> Result<Rc<Listeners>> {
    let receiver = unsafe { core.GetDevToolsProtocolEventReceiver(w!("Tracing.dataCollected"))? };
    let complete = unsafe { core.GetDevToolsProtocolEventReceiver(w!("Tracing.tracingComplete"))? };
    let mut printed = false;
    let data = Event::create(Box::new(move |_, args| {
        if let Some(args) = args.filter(|_| !printed) {
            let json = unsafe {
                super::read_page_text(
                    |out| args.ParameterObjectAsJson(out),
                    String::from_utf16_lossy,
                )?
            };
            if let Some(line) = report(&json, pid) {
                printed = true;
                let _ = writeln!(std::io::stdout().lock(), "X allocator MiB pid={pid} {line}");
            }
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { receiver.add_DevToolsProtocolEventReceived(&data, &mut token)? };
    let listeners = Rc::new(Listeners {
        data: receiver,
        complete,
        data_token: Cell::new(Some(token)),
        complete_token: Cell::new(None),
    });
    let detach = listeners.clone();
    let done = Event::create(Box::new(move |_, _| {
        detach.detach();
        Ok(())
    }));
    let mut token = 0;
    if let Err(error) = unsafe {
        listeners
            .complete
            .add_DevToolsProtocolEventReceived(&done, &mut token)
    } {
        listeners.detach();
        return Err(error);
    }
    listeners.complete_token.set(Some(token));
    Ok(listeners)
}

#[test]
fn only_named_sizes_for_the_requested_renderer() {
    let batch = r#"{"value":[{"ph":"v","pid":19,"args":{"dumps":{"allocators":{"malloc":{"attrs":{"size":{"value":"100000"}}},"private_name":{"attrs":{"size":{"value":"400000"}}}}}}}]}"#;
    assert_eq!(report(batch, 19).as_deref(), Some("malloc.size=1.00"));
    assert_eq!(report(batch, 20), None);
}

#[test]
fn overlapping_allocator_sizes_stay_separate() {
    let batch = serde_json::json!({"value": [{"ph": "v", "pid": 19, "args": {"dumps": {"allocators": {
        "malloc": {"attrs": {"size": {"value": "300000"}, "effective_size": {"value": "200000"},
            "allocated_objects_size": {"value": "100000"}, "private_attr": {"value": "400000"}}},
        "v8": {"attrs": {"size": {"value": "100000"}, "allocated_objects_size": {"value": "100000"}}},
        "v8/main": {"attrs": {"effective_size": {"value": "80000"}, "size": {"value": "invalid"}}}
    }}}}]}).to_string();
    assert_eq!(
        report(&batch, 19).as_deref(),
        Some(
            "v8.size=1.00 v8/main.effective_size=0.50 malloc.effective_size=2.00 malloc.size=3.00 malloc.allocated_objects_size=1.00"
        )
    );
}

#[test]
fn native_breakdown_exports_only_explicit_byte_fields() {
    let batch =
        serde_json::json!({"value": [{"ph": "v", "pid": 19, "args": {"dumps": {"allocators": {
            "malloc/partitions/allocator": {"attrs": {
                "size": {"units": "bytes", "value": "500000"},
                "allocated_objects_size": {"units": "bytes", "value": "300000"},
                "virtual_committed_size": {"units": "bytes", "value": "600000"},
                "decommittable_size": {"units": "bytes", "value": "80000"},
                "discardable_size": {"units": "bytes", "value": "0"},
                "wasted": {"units": "objects", "value": "100000"},
                "fragmentation": {"units": "percent", "value": "20"}
            }},
            "malloc/partitions/allocator/thread_cache": {"attrs": {
                "metadata_overhead": {"units": "bytes", "value": "40000"}
            }},
            "malloc/partitions/allocator/thread_cache/0x1234": {"attrs": {
                "size": {"units": "bytes", "value": "100000"}
            }},
            "web_cache/Image_resources/https://example.invalid": {"attrs": {
                "size": {"units": "bytes", "value": "100000"}
            }}
        }}}}]})
        .to_string();
    assert_eq!(
        report(&batch, 19).as_deref(),
        Some(concat!(
            "malloc/partitions/allocator.size=5.00 ",
            "malloc/partitions/allocator.allocated_objects_size=3.00 ",
            "malloc/partitions/allocator.virtual_committed_size=6.00 ",
            "malloc/partitions/allocator.decommittable_size=0.50 ",
            "malloc/partitions/allocator.discardable_size=0.00 ",
            "malloc/partitions/allocator/thread_cache.metadata_overhead=0.25"
        ))
    );
}

#[test]
fn reports_only_named_parkable_string_sizes() {
    let batch =
        serde_json::json!({"value": [{"ph": "v", "pid": 19, "args": {"dumps": {"allocators": {
            "parkable_strings": {"attrs": {"original_size": {"value": "200000"},
                "compressed_size": {"value": "100000"}, "savings_size": {"value": "100000"},
                "on_disk_size": {"value": "0"}, "private_attr": {"value": "400000"}}}
        }}}}]})
        .to_string();
    assert_eq!(
        report(&batch, 19).as_deref(),
        Some(
            "parkable_strings.original_size=2.00 parkable_strings.compressed_size=1.00 parkable_strings.savings_size=1.00 parkable_strings.on_disk_size=0.00"
        )
    );
}
