//! The full HTML view of a message. It uses the web view that is part of Windows, only while it
//! is open, so reading as text costs nothing.

use super::*;
use crate::page;
use std::borrow::Cow;
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::http::{Request, Response};
use wry::{NewWindowResponse, Rect, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows};

pub struct HtmlView {
    key: Key,
    // Dropped before the folder it works in.
    view: WebView,
    _context: WebContext,
}

/// The web view needs a folder for its cache. Nothing of a message stays in it.
fn folder() -> std::path::PathBuf {
    match (std::env::var_os("KINGLET_DATA"), std::env::var_os("LOCALAPPDATA")) {
        (None, Some(local)) => Path::new(&local).join("Kinglet"),
        _ => config::dir(),
    }
    .join("WebView")
}

impl App {
    /// Switches the open message between its text and its full HTML.
    pub fn toggle_html(self: &Rc<Self>) {
        if self.ui.get_html_shown() {
            return self.close_html();
        }
        if !self.ui.get_has_html() {
            return;
        }
        self.ui.set_html_shown(true);
        // The web view waits for its own process while it starts, outside of the click.
        let weak = Rc::downgrade(self);
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(app) = weak.upgrade() {
                app.open_html();
            }
        });
    }

    pub fn close_html(&self) {
        self.ui.set_html_shown(false);
        let view = self.html.borrow_mut().take();
        if let Some(v) = view {
            // Or the keyboard would belong to a window that is gone.
            let _ = v.view.focus_parent();
        }
    }

    fn open_html(self: &Rc<Self>) {
        let (key, html, raw) = {
            let st = self.st.borrow();
            let Some(s) = st.shown.as_ref().filter(|_| self.ui.get_html_shown()) else { return };
            let Some(html) = &s.mail.html else { return };
            (s.key.clone(), html.clone(), s.raw.clone())
        };
        match self.build_html(key.clone(), page::build(&html), raw) {
            Ok(v) => {
                // Another message can be open by now, the start takes a moment.
                let still = self.ui.get_html_shown() && self.st.borrow().shown.as_ref().is_some_and(|s| s.key == key);
                if still {
                    *self.html.borrow_mut() = Some(v);
                    self.place_html();
                }
            }
            Err(e) => {
                self.ui.set_html_shown(false);
                self.status(&format!("The HTML view did not open. It needs Microsoft Edge WebView2, which is part of Windows 11: {e}"), true);
            }
        }
    }

    fn build_html(&self, key: Key, page: String, raw: Arc<Vec<u8>>) -> wry::Result<HtmlView> {
        let mut context = WebContext::new(Some(folder()));
        let serve = move |request: Request<Vec<u8>>| -> Response<Cow<'static, [u8]>> {
            let found = page::answer(request.uri().path(), &page, &raw);
            let (status, (kind, body)) = found.map_or((404, ("text/plain".into(), Vec::new())), |f| (200, f));
            Response::builder()
                .status(status)
                .header("Content-Type", kind)
                .header("Content-Security-Policy", page::POLICY)
                .header("Referrer-Policy", "no-referrer")
                .header("X-Content-Type-Options", "nosniff")
                .header("Cache-Control", "no-store")
                .body(Cow::Owned(body))
                .expect("fixed headers")
        };
        let view = WebViewBuilder::new_with_web_context(&mut context)
            .with_custom_protocol("mail".into(), move |_, r| serve(r))
            .with_url("mail://localhost/")
            .with_javascript_disabled()
            .with_incognito(true)
            .with_focused(false)
            .with_browser_accelerator_keys(false)
            .with_background_color((255, 255, 255, 255))
            .with_bounds(self.html_bounds())
            .with_navigation_handler(|url| {
                if url == page::HOME {
                    return true;
                }
                post(move |app| app.html_link(&url));
                false
            })
            .with_new_window_req_handler(|url, _| {
                post(move |app| app.html_link(&url));
                NewWindowResponse::Deny
            })
            .with_download_started_handler(|_, _| false)
            .build_as_child(&self.ui.window().window_handle())?;
        Ok(HtmlView { key, view, _context: context })
    }

    fn html_link(self: &Rc<Self>, url: &str) {
        if richtext::allowed(url) {
            self.link(url);
        }
    }

    fn html_bounds(&self) -> Rect {
        let ui = &self.ui;
        Rect {
            position: LogicalPosition::new(ui.get_html_x(), ui.get_html_y()).into(),
            size: LogicalSize::new(ui.get_html_width().max(1.0), ui.get_html_height().max(1.0)).into(),
        }
    }

    /// Keeps the web view over the text, and out of the way of questions. It is a window of its
    /// own, so nothing of ours can be drawn over it.
    pub fn place_html(&self) {
        let html = self.html.borrow();
        let Some(v) = html.as_ref() else { return };
        let free = self.ui.get_message_shown() && self.ui.get_ask_buttons().row_count() == 0;
        let _ = v.view.set_bounds(self.html_bounds());
        let _ = v.view.set_visible(free);
    }

    /// Every message opens as text.
    pub fn leave_html(&self, shown: Option<&Key>) {
        let other = self.html.borrow().as_ref().is_some_and(|v| Some(&v.key) != shown);
        if other || shown.is_none() {
            self.close_html();
        }
    }

    /// Gives the keyboard back after a click outside of the page.
    pub fn leave_page(&self) {
        if let Some(v) = self.html.borrow().as_ref() {
            let _ = v.view.focus_parent();
        }
    }
}
