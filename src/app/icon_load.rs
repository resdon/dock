//! Icon loading from disk.
//!
//! Background thread that resolves icon paths via XDG and decodes
//! PNG/SVG files into RGBA pixel data.

use std::sync::mpsc;
use std::thread;

use crate::state::IconLoadResult;

#[derive(Default)]
struct IconCandidateFailures<'a> {
    missing_path: Vec<&'a str>,
    decode_failed: Vec<(&'a str, std::path::PathBuf)>,
}

impl IconCandidateFailures<'_> {
    fn summary(&self) -> String {
        format!(
            "missing_path={:?} decode_failed={:?}",
            self.missing_path, self.decode_failed
        )
    }
}

pub struct IconLoadRequest {
    /// Application/window key under which the decoded pixels are cached.
    pub app_id: String,
    /// Identifier used for icon-path resolution; may be a Steam game icon ID.
    pub lookup_app_id: String,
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
                    "worker loading app_id={} lookup_app_id={} requested_size={}",
                    req.app_id, req.lookup_app_id, req.size
                ));
                let mut loaded_icon = false;
                let mut failures = IconCandidateFailures::default();
                for (candidate_index, lookup_id) in
                    [&req.lookup_app_id, &req.app_id].into_iter().enumerate()
                {
                    if candidate_index == 1 && req.lookup_app_id == req.app_id {
                        continue;
                    }

                    let icon_path = crate::resolvers::get_icon_path(lookup_id).or_else(|| {
                        let path = crate::resolvers::search_icon_list_file(lookup_id);
                        if let Some(path) = &path {
                            crate::diagnostics::icon_debug(format_args!(
                                "resolved app_id={} lookup_app_id={} path={} source=icon_list",
                                req.app_id,
                                lookup_id,
                                path.display()
                            ));
                        }
                        path
                    });

                    let Some(path) = icon_path else {
                        failures.missing_path.push(lookup_id);
                        continue;
                    };

                    if let Some((width, _height, rgba)) =
                        crate::terminal_graphics::load_image_raw_rgba(&path, req.size.max(1))
                    {
                        crate::diagnostics::icon_debug(format_args!(
                            "loaded app_id={} lookup_app_id={} path={} width={} requested_size={}",
                            req.app_id,
                            lookup_id,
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
                        loaded_icon = true;
                        break;
                    }
                    failures.decode_failed.push((lookup_id, path));
                }
                if loaded_icon {
                    continue;
                }

                // Failed icon lookup gets a static fallback. A perpetual loading
                // animation used to keep the main loop rendering at 12 FPS forever,
                // which multiplied popup-fade CPU usage and prevented true idle.
                if let Some((default_bytes, size)) = crate::state::load_generic_fallback_bytes() {
                    crate::diagnostics::icon_debug(format_args!(
                        "icon lookup exhausted app_id={} lookup_app_id={} {}; fallback=generic size={size}",
                        req.app_id,
                        req.lookup_app_id,
                        failures.summary()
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
                        "icon lookup exhausted app_id={} lookup_app_id={} {}; fallback=unavailable",
                        req.app_id,
                        req.lookup_app_id,
                        failures.summary()
                    ));
                }
            }
        });

        Self { tx }
    }

    pub fn request(&self, app_id: String, lookup_app_id: String, size: u32) {
        let _ = self.tx.send(IconLoadRequest {
            app_id,
            lookup_app_id,
            size,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::IconCandidateFailures;

    #[test]
    fn failure_summary_separates_missing_paths_from_decode_failures() {
        let failures = IconCandidateFailures {
            missing_path: vec!["dontstarve_steam"],
            decode_failed: vec![(
                "steam_icon_219740",
                std::path::PathBuf::from("/icons/steam_icon_219740.png"),
            )],
        };

        assert_eq!(
            failures.summary(),
            "missing_path=[\"dontstarve_steam\"] decode_failed=[(\"steam_icon_219740\", \"/icons/steam_icon_219740.png\")]"
        );
    }
}
