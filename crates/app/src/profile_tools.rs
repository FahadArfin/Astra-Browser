//! Profile actions that need WebView2 even when the only tab is the native start page.
//! Consent and disabled-extension inventory do not require a controller.
use super::*;
use extension_ui::EntryPoint;

#[derive(Clone, Copy)]
pub(super) enum Tool {
    ClearData,
    PasswordStatus,
    ClearSavedPasswords,
    Extensions(EntryPoint),
}

#[derive(Clone, Copy)]
pub(super) struct Request {
    window: u64,
    tool: Tool,
    pub(super) generation: Option<u64>,
}

fn open_in_profile_tab(window: u64) -> Rc<dyn Fn(&'static str)> {
    Rc::new(move |url| queue(Msg::DroppedLink(window, url.into())))
}

impl App {
    pub(super) fn request_profile_tool(&mut self, window: u64, tool: Tool) -> Result<(), String> {
        let hwnd = self.frames[&window].hwnd;
        if matches!(tool, Tool::PasswordStatus | Tool::ClearSavedPasswords) && self.profile.private
        {
            return Err("Password tools are available in regular Astra profiles.".into());
        }
        if matches!(tool, Tool::Extensions(EntryPoint::Manager)) && !self.extensions {
            extension_ui::disabled(
                hwnd,
                &self.state.inventory,
                post(),
                open_in_profile_tab(window),
                &self.state.settings,
            );
            return Ok(());
        }
        if matches!(tool, Tool::Extensions(EntryPoint::ActionPicker(_))) && !self.extensions {
            dialog::info(
                hwnd,
                "Extensions are turned off",
                "Enable extension support in Settings and restart Astra to open extension actions.",
            );
            return Ok(());
        }
        if self.profile_tool.is_some() {
            return Err("Astra is opening a profile tool. Try again in a moment.".into());
        }
        if matches!(tool, Tool::ClearData)
            && !dialog::confirm(
                hwnd,
                "Clear browsing data",
                concat!(
                    "Clear this profile's history, cookies, website storage, cache, download history, ",
                    "recently closed tabs and recovery backups?\n\n",
                    "This signs you out of websites. Bookmarks and open tabs remain."
                ),
            )
        {
            return Ok(());
        }
        let request = Request {
            window,
            tool,
            generation: None,
        };
        // Keep password removal alive independently of browser tabs. Closing
        // the initiating WebView before completion can suppress its callback.
        if let Some(live) = self
            .live
            .values()
            .next()
            .filter(|_| !matches!(tool, Tool::ClearSavedPasswords))
        {
            self.run_profile_tool(request, &live.view.core, None);
            return Ok(());
        }
        self.engine_failed = false;
        self.profile_tool = Some(request);
        self.sync()
    }

    pub(super) fn start_profile_tool(&mut self) -> Result<(), String> {
        let Some(request) = self
            .profile_tool
            .as_mut()
            .filter(|r| r.generation.is_none())
        else {
            return Ok(());
        };
        let Some(frame) = self.frames.get(&request.window) else {
            self.profile_tool = None;
            return Ok(());
        };
        let Some(env) = &self.env else {
            return Ok(());
        };
        self.serial += 1;
        request.generation = Some(self.serial);
        // This controller is never navigated or inserted into the session.
        if env
            .create(
                frame.hwnd as isize,
                0,
                self.profile.private,
                &self.state.settings,
                send(self.serial),
            )
            .is_err()
        {
            self.profile_tool = None;
            return Err("WebView2 could not open the profile tool.".into());
        }
        Ok(())
    }

    pub(super) fn finish_profile_tool(&self, request: Request, view: View) {
        let core = view.core.clone();
        self.run_profile_tool(request, &core, Some(view));
    }

    fn run_profile_tool(&self, request: Request, core: &ICoreWebView2, temporary: Option<View>) {
        let wid = request.window;
        let Some(frame) = self.frames.get(&wid) else {
            return;
        };
        match request.tool {
            Tool::PasswordStatus => site_ui::show_password_status(frame.hwnd, core),
            Tool::ClearData => {
                engine::privacy::clear(core, move |ok| {
                    // Close the temporary controller after the COM callback returns.
                    if let Some(view) = temporary {
                        queue(Msg::Exec(Box::new(move || drop(view))));
                    }
                    queue(Msg::Cleared(wid, ok));
                });
            }
            Tool::ClearSavedPasswords => {
                engine::privacy::clear_saved_passwords(core, move |ok| {
                    if let Some(view) = temporary {
                        queue(Msg::Exec(Box::new(move || drop(view))));
                    }
                    queue(Msg::SavedPasswordsCleared(wid, ok));
                });
            }
            Tool::Extensions(entry) => {
                let frankerfacez_chat = self.state.session.window(wid).and_then(|window| {
                    let tab = self.state.session.tab(window.active)?;
                    let live = self.live.get(&tab.id)?;
                    if tab.failed
                        || tab.loading
                        || tab.sleeping
                        || tab.discarded
                        || live.suspended_at.is_some()
                    {
                        return None;
                    }
                    extension_ui::FrankerFaceZChat::capture(&live.view, &tab.url)
                });
                // The manager retains its dispatch function across asynchronous operations.
                let dispatch: Post = Rc::new(move |task| {
                    let _keep_alive = &temporary;
                    queue(Msg::Exec(task));
                });
                extension_ui::show(
                    frame.hwnd,
                    entry,
                    extension_ui::Context {
                        core,
                        frankerfacez_chat,
                    },
                    &self.state.inventory,
                    dispatch,
                    open_in_profile_tab(wid),
                    &self.state.settings,
                );
            }
        }
    }
}
