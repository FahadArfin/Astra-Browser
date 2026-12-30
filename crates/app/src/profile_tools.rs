//! Profile actions that need WebView2 even when the only tab is the native start page.
//! Consent and disabled-extension inventory do not require a controller.
use super::*;
use extension_ui::EntryPoint;
use site_ui::AutofillPreference;

#[derive(Clone, Copy)]
pub(super) enum Tool {
    ClearData,
    PasswordStatus,
    ClearSavedPasswords,
    ClearSavedAutofill,
    SetAutofill(AutofillPreference, bool),
    Extensions(EntryPoint),
    CheckExtensionPins,
}

impl Tool {
    fn clears_data(self) -> bool {
        matches!(
            self,
            Self::ClearData | Self::ClearSavedPasswords | Self::ClearSavedAutofill
        )
    }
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
        if self.profile.private
            && matches!(
                tool,
                Tool::PasswordStatus
                    | Tool::ClearSavedPasswords
                    | Tool::ClearSavedAutofill
                    | Tool::SetAutofill(..)
            )
        {
            return Err("Password tools are available in regular Astra profiles.".into());
        }
        if matches!(tool, Tool::Extensions(EntryPoint::Toolbar(_))) && !self.extensions {
            extension_ui::toolbar(
                hwnd,
                window,
                self.state.settings.block_ads,
                &[],
                None,
                &open_in_profile_tab(window),
            );
            return Ok(());
        }
        if matches!(tool, Tool::Extensions(EntryPoint::Manager)) && !self.extensions {
            extension_ui::disabled(
                hwnd,
                window,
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
        if matches!(tool, Tool::ClearData) {
            if !dialog::confirm(
                hwnd,
                "Clear browsing data",
                concat!(
                    "Clear this profile's history, cookies, website storage, cache, download history, ",
                    "recently closed tabs, bookmark undo history and recovery backups?\n\n",
                    "This signs you out of websites. Bookmarks and open tabs remain."
                ),
            ) {
                return Ok(());
            }
            self.bookmark_undo.clear();
        }
        if let Tool::SetAutofill(preference, false) = tool {
            if self.live.is_empty() {
                // A completion can already be queued with the previous opt-in
                // while the confirmation is open. Recreate those views under the
                // new policy, even if saving the change for restart fails.
                self.update_autofill_policy(preference, false);
                self.creating.requeue_after_revocation(&mut self.eager);
                if let Err(error) = self.save_autofill_preference(preference, false) {
                    dialog::info(hwnd, preference.title(), &format!(
                        "Astra disabled this setting for this session. The existing opt-in may take effect on restart. Restore access to the profile and retry.\n\n{error}"));
                    return Ok(());
                }
            }
        }
        let request = Request {
            window,
            tool,
            generation: None,
        };
        // Closing a WebView during clearing can suppress its callback. Keep
        // the clearing controller independent of tabs and browser windows.
        if let Some(core) = self
            .live
            .values()
            .next()
            .filter(|_| !tool.clears_data())
            .map(|live| live.view.core.clone())
        {
            return self.run_profile_tool(request, core, None);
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
        let parent = if request.tool.clears_data() {
            // WebView2 accepts HWND_MESSAGE for an invisible controller.
            HWND_MESSAGE
        } else if let Some(frame) = self.frames.get(&request.window) {
            frame.hwnd
        } else {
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
                parent as isize,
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

    pub(super) fn finish_profile_tool(
        &mut self,
        request: Request,
        view: View,
    ) -> Result<(), String> {
        let core = view.core.clone();
        self.run_profile_tool(request, core, Some(view))
    }

    fn save_autofill_preference(
        &self,
        preference: AutofillPreference,
        enabled: bool,
    ) -> Result<(), String> {
        match preference {
            AutofillPreference::PasswordSaving => self.profile.set_password_saving(enabled),
            AutofillPreference::GeneralAutofill => self.profile.set_general_autofill(enabled),
        }
    }

    fn update_autofill_policy(&mut self, preference: AutofillPreference, enabled: bool) {
        match preference {
            AutofillPreference::PasswordSaving => {
                self.password_saving_revoked = !enabled;
                if let Some(environment) = &self.env {
                    environment.set_password_saving_preference(enabled);
                }
            }
            AutofillPreference::GeneralAutofill => {
                self.general_autofill_revoked = !enabled;
                if let Some(environment) = &self.env {
                    environment.set_general_autofill_preference(enabled);
                }
            }
        }
    }

    fn change_autofill(
        &mut self,
        hwnd: HWND,
        core: &ICoreWebView2,
        preference: AutofillPreference,
        enabled: bool,
    ) -> Result<(), String> {
        if self.env.is_none() {
            return Ok(());
        }
        let title = preference.title();
        let preference_error = self.save_autofill_preference(preference, enabled).err();
        if let Some(error) = preference_error.as_deref().filter(|_| enabled) {
            dialog::info(hwnd, title, error);
            return Ok(());
        }
        let report = |message: &str| {
            if let Some(error) = &preference_error {
                dialog::info(
                    hwnd,
                    title,
                    &format!(
                        "{message}\n\nAstra could not save this change for future launches. An existing opt-in may take effect when you reopen this profile. Restore access to the profile and retry.\n\n{error}"
                    ),
                );
            } else {
                dialog::info(hwnd, title, message);
            }
        };
        // Apply a revocation for this run even when its marker cannot be removed.
        // Use the new policy for any controller that finishes creating while
        // the runtime is updating the preference shared by all current views.
        self.update_autofill_policy(preference, enabled);
        let applied = match preference {
            AutofillPreference::PasswordSaving => {
                engine::privacy::set_password_saving(core, enabled)
            }
            AutofillPreference::GeneralAutofill => {
                engine::privacy::set_general_autofill(core, enabled)
            }
        }
        .is_ok();
        if !enabled && !applied {
            // A controller created before the revocation may still have
            // the preference on. Discard queued controllers as well as live
            // ones so every replacement must verify the disabled setting.
            self.stop_capture();
            self.creating.clear();
            self.eager.clear();
            for (id, _) in self.live.drain() {
                ui::icons::clear(id);
                ui::previews::clear(id);
                if let Some(tab) = self.state.session.tab_mut(id) {
                    tab.failed = true;
                    tab.loading = false;
                    tab.audio = false;
                    tab.title = format!("{title} could not be turned off. Press F5 to retry.");
                }
            }
            self.dirty = true;
            let synced = self.sync();
            report(&format!(
                "Astra stopped the affected tabs because it could not verify that {title} was off. Reload a tab to retry."
            ));
            return synced;
        }
        let message = match (applied, preference, enabled) {
            (false, _, _) => "Astra saved your preference. Close all windows for this profile and reopen Astra to retry applying it.",
            (true, AutofillPreference::PasswordSaving, true) => "WebView2 password saving is on for this Astra profile.",
            (true, AutofillPreference::PasswordSaving, false) => "WebView2 password saving is off for this Astra profile. Previously saved passwords can still autofill until you remove them.",
            (true, AutofillPreference::GeneralAutofill, true) => "WebView2 general autofill is on for this Astra profile.",
            (true, AutofillPreference::GeneralAutofill, false) => "WebView2 general autofill is off for this Astra profile.",
        };
        report(message);
        Ok(())
    }

    fn run_profile_tool(
        &mut self,
        request: Request,
        core: ICoreWebView2,
        temporary: Option<View>,
    ) -> Result<(), String> {
        let wid = request.window;
        let hwnd = self.frames.get(&wid).map(|frame| frame.hwnd);
        match (request.tool, hwnd) {
            (Tool::PasswordStatus, Some(hwnd)) => {
                let message = site_ui::password_status_report(&core);
                drop(core);
                // The native dialog only needs the report. Close a temporary view now.
                drop(temporary);
                dialog::info(hwnd, site_ui::PASSWORD_STATUS_TITLE, &message);
            }
            (Tool::SetAutofill(preference, enabled), Some(hwnd)) => {
                return self.change_autofill(hwnd, &core, preference, enabled);
            }
            (Tool::ClearData, _) => {
                engine::privacy::clear(&core, move |ok| {
                    // Close the temporary controller after the COM callback returns.
                    if let Some(view) = temporary {
                        queue(Msg::Exec(Box::new(move || drop(view))));
                    }
                    queue(Msg::Cleared(wid, ok));
                });
            }
            (Tool::ClearSavedPasswords, _) => {
                engine::privacy::clear_saved_passwords(&core, move |ok| {
                    if let Some(view) = temporary {
                        queue(Msg::Exec(Box::new(move || drop(view))));
                    }
                    queue(Msg::SavedPasswordsCleared(wid, ok));
                });
            }
            (Tool::ClearSavedAutofill, _) => {
                engine::privacy::clear_saved_autofill(&core, move |ok| {
                    if let Some(view) = temporary {
                        queue(Msg::Exec(Box::new(move || drop(view))));
                    }
                    queue(Msg::SavedAutofillCleared(wid, ok));
                });
            }
            (Tool::Extensions(entry), Some(hwnd)) => {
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
                    hwnd,
                    entry,
                    extension_ui::Context {
                        profile_dir: &self.profile.dir,
                        core: &core,
                        frankerfacez_chat,
                    },
                    &self.state.inventory,
                    dispatch,
                    open_in_profile_tab(wid),
                    &self.state.settings,
                );
            }
            (Tool::CheckExtensionPins, _) => {
                extension_ui::pins::check_inventory(&core, &self.state.settings, move || {
                    drop(temporary);
                });
            }
            _ => {}
        }
        Ok(())
    }
}
