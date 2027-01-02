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
        for key in [
            "v8",
            "v8/main",
            "v8/main/heap/code_space",
            "v8/main/heap/code_large_object_space",
            "v8/workers",
            "blink_gc",
            "blink_objects",
            "parkable_strings",
            "malloc",
            "partition_alloc",
            "partition_alloc/partitions/array_buffer",
            "partition_alloc/partitions/buffer",
            "web_cache",
            "web_cache/Image_resources",
            "web_cache/Script_resources",
            "skia",
            "cc",
            "gpu",
            "media",
            "discardable",
            "shared_memory",
        ] {
            let attrs = &a[key]["attrs"];
            // The fields describe overlapping bytes. Parent and child dumps also overlap.
            let fields: &[&str] = match key {
                "malloc" => &["effective_size", "size", "allocated_objects_size"],
                "parkable_strings" => &[
                    "effective_size",
                    "size",
                    "original_size",
                    "compressed_size",
                    "savings_size",
                    "on_disk_size",
                ],
                _ => &["effective_size", "size"],
            };
            for &field in fields {
                if let Some(size) = attrs[field]["value"]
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
