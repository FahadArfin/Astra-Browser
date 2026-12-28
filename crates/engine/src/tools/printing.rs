//! Native WebView2 PDF export to a destination explicitly selected by the user.

use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2PrintSettings, ICoreWebView2_7,
};
use webview2_com::{NavigationStartingEventHandler, PrintToPdfCompletedHandler};
use windows::core::{Interface, PCWSTR};
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

const DESTINATION_EXISTS: &str = "A file with that name already exists. Choose a new PDF filename.";

pub fn print_to_pdf(
    core: &ICoreWebView2,
    choose_destination: impl FnOnce() -> Option<PathBuf>,
    complete: impl FnOnce(Result<(), String>) + 'static,
) -> Result<(), String> {
    let view = core
        .cast::<ICoreWebView2_7>()
        .map_err(|_| "Print to PDF is unavailable in this WebView2 Runtime.".to_owned())?;

    // The native file picker pumps messages while it waits for the user.
    let changed = Rc::new(Cell::new(false));
    let changed_on_navigation = Rc::clone(&changed);
    let navigation = NavigationStartingEventHandler::create(Box::new(move |_, _| {
        changed_on_navigation.set(true);
        Ok(())
    }));
    let mut token = 0;
    unsafe { core.add_NavigationStarting(&navigation, &mut token) }.map_err(|err| {
        format!(
            "Could not prepare the page for PDF printing. ({})",
            err.code()
        )
    })?;
    let path = choose_destination();
    let _ = unsafe { core.remove_NavigationStarting(token) };
    let Some(path) = path else { return Ok(()) };
    if changed.get() {
        return Err(
            "The page navigated while choosing a destination. Open Print to PDF again.".into(),
        );
    }

    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        || !path.file_name().is_some_and(|name| {
            !name
                .encode_wide()
                .any(|unit| unit == 0 || unit == u16::from(b':'))
        })
    {
        return Err("Choose a valid filename ending in .pdf.".into());
    }
    match fs::symlink_metadata(&path) {
        Ok(_) => return Err(DESTINATION_EXISTS.into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("Could not access the PDF destination. ({err})")),
    }

    let staged = StagedPdf::new(path.parent().ok_or("Choose a folder for the PDF.")?)
        .map_err(|err| format!("Could not prepare the PDF destination. ({err})"))?;
    let output = wide_path(&staged.output);
    let handler = PrintToPdfCompletedHandler::create(Box::new(move |status, success| {
        let result = match status {
            Err(err) => Err(format!(
                "WebView2 could not print this page to PDF. ({})",
                err.code()
            )),
            Ok(()) if !success => Err("WebView2 could not print this page to PDF.".into()),
            Ok(()) => staged.publish(&path),
        };
        drop(staged);
        complete(result);
        Ok(())
    }));
    unsafe {
        view.PrintToPdf(
            PCWSTR(output.as_ptr()),
            None::<&ICoreWebView2PrintSettings>,
            &handler,
        )
    }
    .map_err(|err| format!("WebView2 could not start PDF printing. ({})", err.code()))
}

struct StagedPdf {
    folder: PathBuf,
    output: PathBuf,
}

impl StagedPdf {
    fn new(parent: &Path) -> io::Result<Self> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        for _ in 0..32 {
            let folder = parent.join(format!(
                ".astra-pdf-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&folder) {
                Ok(()) => {
                    let output = folder.join("page.pdf");
                    return Ok(Self { folder, output });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Temporary PDF folder is occupied",
        ))
    }

    fn publish(&self, destination: &Path) -> Result<(), String> {
        let mut header = [0; 5];
        File::open(&self.output)
            .and_then(|mut file| file.read_exact(&mut header))
            .map_err(|err| format!("Could not read the generated PDF. ({err})"))?;
        if &header != b"%PDF-" {
            return Err("WebView2 did not produce a valid PDF header.".into());
        }

        // A same-volume move commits the completed file without replacing a raced destination.
        let source = wide_path(&self.output);
        let target = wide_path(destination);
        if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0) } != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::AlreadyExists {
            return Err(DESTINATION_EXISTS.into());
        }
        Err(format!("Could not save the generated PDF. ({err})"))
    }
}

impl Drop for StagedPdf {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.output);
        let _ = fs::remove_dir(&self.folder);
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
