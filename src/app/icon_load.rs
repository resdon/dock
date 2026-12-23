//! Icon loading from disk.
//!
//! Background thread that resolves icon paths via XDG and decodes
//! PNG/SVG files into RGBA pixel data.

use std::sync::mpsc;
use std::thread;

use crate::state::IconLoadResult;

pub struct IconLoadRequest {
    pub app_id: String,
    pub size: u32,
}

pub struct IconLoader {
    tx: mpsc::Sender<IconLoadRequest>,
}

impl IconLoader {
    pub fn new(result_tx: mpsc::Sender<IconLoadResult>) -> Self {
        let (tx, rx) = mpsc::channel::<IconLoadRequest>();

        thread::spawn(move || {
            while let Ok(req) = rx.recv() {
                crate::diagnostics::icon_debug(format_args!(
                    "worker loading app_id={} requested_size={}",
                    req.app_id, req.size
                ));
                let icon_path = match crate::resolvers::get_icon_path(&req.app_id) {
                    Some(path) => Some(path),
                    None => {
                        let path = crate::resolvers::search_icon_list_file(&req.app_id);
                        if let Some(path) = &path {
                            crate::diagnostics::icon_debug(format_args!(
                                "resolved app_id={} path={} source=icon_list",
                                req.app_id,
                                path.display()
                            ));
                        }
                        path
                    }
                };

                if let Some(ref path) = icon_path {
                    if let Some((width, _height, rgba)) =
                        crate::terminal_graphics::load_image_raw_rgba(path, req.size.max(1))
                    {
                        crate::diagnostics::icon_debug(format_args!(
                            "loaded app_id={} path={} width={} requested_size={}",
                            req.app_id,
                            path.display(),
                            width,
                            req.size
                        ));
                        if result_tx
                            .send(IconLoadResult {
                                app_id: req.app_id.clone(),
                                rgba,
                                size: width,
                                animation: None,
                            })
                            .is_err()
                        {
                            crate::diagnostics::icon_debug(format_args!(
                                "discarded app_id={}: result receiver closed",
                                req.app_id
                            ));
                        }
                        continue;
                    }
                    crate::diagnostics::icon_debug(format_args!(
                        "decode failed app_id={} path={} requested_size={}; using fallback",
                        req.app_id,
                        path.display(),
                        req.size
                    ));
                } else {
                    crate::diagnostics::icon_debug(format_args!(
                        "no icon path found app_id={}; using fallback",
                        req.app_id
                    ));
                }

                // Failed icon lookup gets a static fallback. A perpetual loading
                // animation used to keep the main loop rendering at 12 FPS forever,
                // which multiplied popup-fade CPU usage and prevented true idle.
                if let Some((default_bytes, size)) = crate::state::load_generic_fallback_bytes() {
                    crate::diagnostics::icon_debug(format_args!(
                        "using generic fallback app_id={} size={size}",
                        req.app_id
                    ));
                    if result_tx
                        .send(IconLoadResult {
                            app_id: req.app_id.clone(),
                            rgba: default_bytes,
                            size,
                            animation: None,
                        })
                        .is_err()
                    {
                        crate::diagnostics::icon_debug(format_args!(
                            "discarded fallback app_id={}: result receiver closed",
                            req.app_id
                        ));
                    }
                } else {
                    crate::diagnostics::icon_debug(format_args!(
                        "generic fallback unavailable app_id={}",
                        req.app_id
                    ));
                }
            }
        });

        Self { tx }
    }

    pub fn request(&self, app_id: String, size: u32) {
        let _ = self.tx.send(IconLoadRequest { app_id, size });
    }
}
