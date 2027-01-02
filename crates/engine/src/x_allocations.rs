//! Optional single allocator snapshot. Never export trace events or arbitrary allocator names.
use serde_json::Value;
use std::io::Write;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler as Done,
    DevToolsProtocolEventReceivedEventHandler as Event,
    Microsoft::Web::WebView2::Win32::ICoreWebView2,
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
            "v8/workers",
            "blink_gc",
            "blink_objects",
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
            if let Some(size) = attrs["size"]["value"]
                .as_str()
                .and_then(|s| u64::from_str_radix(s, 16).ok())
            {
                rows.push(format!("{key}={:.2}", size as f64 / 1048576.));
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
        let dump = Done::create(Box::new(move |_, _| {
            // Register only for our own trace and detach when delivery completes.
            let _ = listen(&finish, pid);
            end(&finish)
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
            end(&view)?;
        }
        Ok(())
    }));
    unsafe {
        core.CallDevToolsProtocolMethod(w!("Tracing.start"),w!(r#"{"categories":"-*,disabled-by-default-memory-infra","transferMode":"ReportEvents","options":"record-until-full"}"#),&start)
    }
}

fn end(core: &ICoreWebView2) -> Result<()> {
    let done = Done::create(Box::new(|_, _| Ok(())));
    unsafe { core.CallDevToolsProtocolMethod(w!("Tracing.end"), w!("{}"), &done) }
}

fn listen(core: &ICoreWebView2, pid: u32) -> Result<()> {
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
    let detach = receiver.clone();
    let done = Event::create(Box::new(move |_, _| {
        let _ = unsafe { detach.remove_DevToolsProtocolEventReceived(token) };
        Ok(())
    }));
    if let Err(error) = unsafe { complete.add_DevToolsProtocolEventReceived(&done, &mut 0) } {
        let _ = unsafe { receiver.remove_DevToolsProtocolEventReceived(token) };
        return Err(error);
    }
    Ok(())
}

#[test]
fn only_named_sizes_for_the_requested_renderer() {
    let batch = r#"{"value":[{"ph":"v","pid":19,"args":{"dumps":{"allocators":{"malloc":{"attrs":{"size":{"value":"100000"}}},"private_name":{"attrs":{"size":{"value":"400000"}}}}}}}]}"#;
    assert_eq!(report(batch, 19).as_deref(), Some("malloc=1.00"));
    assert_eq!(report(batch, 20), None);
}
