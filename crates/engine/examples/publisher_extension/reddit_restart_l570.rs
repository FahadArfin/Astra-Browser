//! Verify a publisher preference across separate WebView2 processes.

use super::{
    await_result, content, inventory, Approved, HiddenHost, Probe, View, Visit, PAGE_TIMEOUT,
};
use engine::extensions::{self, Item, PageKind, Pages, Panel};
use serde_json::Value;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
    time::Instant,
};

const SESSION_FILE: &str = "res-initial-session";

pub(super) fn check(
    root: &Path,
    view: &View,
    folder: &Path,
    approved: &Approved,
    resumed: bool,
    deadline: Instant,
) -> Result<(), String> {
    let mut pid = 0;
    // SAFETY: The controller and the caller belong to the worker's STA.
    unsafe { view.core.BrowserProcessId(&mut pid) }
        .map_err(|error| format!("Read the RES browser process ID: {error}"))?;
    if pid == 0 {
        return Err("WebView2 returned an invalid RES browser process ID.".into());
    }

    let session_file = root.join(SESSION_FILE);
    let probe = Probe::RedditEnhancementSuite;
    if resumed {
        let mut initial = String::new();
        File::open(&session_file)
            .and_then(|file| file.take(65).read_to_string(&mut initial))
            .map_err(|error| format!("Read the initial RES session identity: {error}"))?;
        let (id, prior_pid) = initial
            .split_once(' ')
            .and_then(|(id, pid)| pid.parse::<u32>().ok().map(|pid| (id, pid)))
            .filter(|(id, pid)| valid_id(id) && *pid > 0)
            .ok_or("The initial RES session identity is invalid.")?;
        if pid == prior_pid {
            return Err("RES reopened on the same WebView2 browser process ID.".into());
        }
        let item = inventory(view, deadline, id, true)?;
        println!("Verified RES extension {id} reopened in a different WebView2 process.");
        let options = approved
            .options()
            .and_then(Value::as_str)
            .map(str::to_owned);
        let pages = Pages::restore(&[options, None]);
        content::reddit_enhancement_suite::prepare(view)?;
        // Start this worker's primary document before creating the options controller.
        content::reddit_enhancement_suite::verify_keyboard_disabled_after_restart(
            view, id, deadline,
        )?;
        let host = HiddenHost::new()?;
        let panel = open_options(view, &host, &item, &pages, deadline)?;
        return content::reddit_enhancement_suite::restore_keyboard_after_restart(
            view, panel, id, &pages, deadline,
        );
    }

    let items = await_result(deadline, "initial RES extension inventory", |done| {
        extensions::list(&view.core, done);
    })?;
    if items.iter().any(|item| !item.is_runtime_component()) {
        return Err("The fresh RES profile unexpectedly contains a user extension.".into());
    }
    probe.check(view, Visit::Baseline, deadline)?;
    let (id, pages) = await_result(deadline, "RES installation", |done| {
        extensions::add_reviewed_with_pages(&view.core, folder, &approved.review, None, done);
    })?
    .ok_or("WebView2 did not return the installed RES extension ID.")?;
    if !valid_id(&id) {
        return Err("WebView2 returned an invalid RES extension ID.".into());
    }
    let item = inventory(view, deadline, &id, true)?;
    println!("Installed and enabled reviewed RES extension {id}.");
    probe.check(view, Visit::Installed, deadline)?;
    {
        let host = HiddenHost::new()?;
        let panel = open_options(view, &host, &item, &pages, deadline)?;
        content::reddit_enhancement_suite::disable_keyboard_for_restart(
            view, panel, &id, &pages, deadline,
        )?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&session_file)
        .and_then(|mut file| write!(file, "{id} {pid}"))
        .map_err(|error| format!("Record the initial RES session identity: {error}"))
}

fn open_options(
    view: &View,
    host: &HiddenHost,
    item: &Item,
    pages: &Pages,
    deadline: Instant,
) -> Result<Panel, String> {
    await_result(
        deadline.min(Instant::now() + PAGE_TIMEOUT),
        "RES options panel",
        |done| {
            extensions::open_panel(
                &view.core,
                host.0 .0 as isize,
                item,
                pages,
                PageKind::Options,
                || {},
                done,
            );
        },
    )
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'a'..=b'p'))
}
