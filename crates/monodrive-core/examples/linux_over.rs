//! Runs the Rust Linux desktop integration (`monodrive-core` with `rules`)
//! against made-up temp folders and prints JSON so `app/linux_parity_tests.blood`
//! can compare Blood against Rust whole.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    linux::run()
}

#[cfg(target_os = "linux")]
mod linux {
    use monodrive_core::{apps, disk, hyprland, info, omarchy, ops, thumbnails, updates, volumes};
    use serde::Deserialize;
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    fn app_json(a: &apps::App) -> Value {
        json!({
            "name": a.name,
            "bundle_id": a.bundle_id,
            "path": a.path.to_string_lossy(),
        })
    }

    #[derive(Deserialize)]
    struct AppsQuery {
        home: PathBuf,
        files: Vec<PathBuf>,
        bundle_ids: Vec<String>,
        wm_classes: Vec<String>,
        desktop_files: Vec<PathBuf>,
        mimes: Vec<String>,
        globs: Vec<(String, String)>,
        offered_sets: Vec<Vec<PathBuf>>,
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let Some(cmd) = args.first().map(String::as_str) else {
            return Err("usage: linux_over <cmd> ...".into());
        };
        let out = match cmd {
            "apps" => {
                let q: AppsQuery = serde_json::from_str(&std::fs::read_to_string(&args[1])?)?;
                let per_file: Vec<Value> = q
                    .files
                    .iter()
                    .map(|p| {
                        let can: Vec<Value> = apps::can_open(p).iter().map(app_json).collect();
                        let def = apps::default_for(p).map(|a| app_json(&a));
                        let icons = apps::icon_names(p);
                        let kind = info::read(p).ok().map(|i| i.kind_name).unwrap_or_default();
                        json!({
                            "path": p.to_string_lossy(),
                            "can_open": can,
                            "default": def,
                            "icon_names": icons,
                            "kind_name": kind,
                        })
                    })
                    .collect();
                let by_id: Vec<Value> = q
                    .bundle_ids
                    .iter()
                    .map(|id| json!({ "id": id, "app": apps::with_bundle_id(id).map(|a| app_json(&a)) }))
                    .collect();
                let by_wm: Vec<Value> = q
                    .wm_classes
                    .iter()
                    .map(|wm| json!({ "wm": wm, "app": apps::with_wm_class(wm).map(|a| app_json(&a)) }))
                    .collect();
                let icons: Vec<Value> = q
                    .desktop_files
                    .iter()
                    .map(|p| json!({ "path": p.to_string_lossy(), "icon": apps::desktop_icon(p) }))
                    .collect();
                let globs: Vec<Value> = q
                    .mimes
                    .iter()
                    .map(|m| json!({ "mime": m, "globs": apps::globs_for(m) }))
                    .collect();
                let matches: Vec<bool> = q
                    .globs
                    .iter()
                    .map(|(pat, name)| apps::name_matches(pat, name))
                    .collect();
                let offered: Vec<Value> = q
                    .offered_sets
                    .iter()
                    .map(|set| {
                        let o = apps::offered(set, apps::can_open, apps::default_for);
                        json!({
                            "has_default": o.has_default,
                            "apps": o.apps.iter().map(app_json).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                let mut udirs: Vec<(String, String)> = disk::user_dirs(&q.home)
                    .into_iter()
                    .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
                    .collect();
                udirs.sort();
                json!({
                    "files": per_file,
                    "by_id": by_id,
                    "by_wm": by_wm,
                    "desktop_icons": icons,
                    "globs_for": globs,
                    "name_matches": matches,
                    "offered": offered,
                    "user_dirs": udirs,
                })
            }
            "make-default" => {
                let app = Path::new(&args[1]);
                let like = Path::new(&args[2]);
                let res = apps::make_default(app, like);
                let cfg = std::env::var("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| {
                        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config")
                    });
                let content = std::fs::read_to_string(cfg.join("mimeapps.list")).ok();
                json!({ "ok": res.is_ok(), "err": res.err(), "mimeapps": content })
            }
            "volumes" => {
                let table = std::fs::read(&args[1])?;
                let home = if args[2].is_empty() {
                    None
                } else {
                    Some(Path::new(&args[2]))
                };
                let mounts = volumes::parity::parse_mounts(&table, home);
                let gvfs_names: Vec<String> = serde_json::from_str(&args[3])?;
                let gvfs: Vec<Option<String>> = gvfs_names
                    .iter()
                    .map(|n| volumes::parity::gvfs_address(n))
                    .collect();
                let stderrs: Vec<String> = serde_json::from_str(&args[4])?;
                let reasons: Vec<String> = stderrs
                    .iter()
                    .map(|s| volumes::parity::udisks_reason(s))
                    .collect();
                json!({ "mounts": mounts, "gvfs": gvfs, "reasons": reasons })
            }
            "omarchy" => {
                json!({
                    "colors": omarchy::colors(),
                    "corners": omarchy::corners(),
                    "font": omarchy::font(),
                })
            }
            "hyprland" => {
                let takes = hyprland::takes_window_rules();
                let res = hyprland::float_windows(&args[1], args[2] == "true");
                json!({ "takes": takes, "float_ok": res.is_ok(), "float_err": res.err() })
            }
            "thumbnail" => {
                let side: u32 = args[2].parse()?;
                match thumbnails::generate(Path::new(&args[1]), side, &|| false) {
                    Ok(b) => json!({ "ok": [b.width, b.height] }),
                    Err(e) => json!({ "err": e }),
                }
            }
            "update-install" => {
                let res = updates::put_in_place_for_test(
                    Path::new(&args[1]),
                    &args[2],
                    &args[3],
                    Path::new(&args[4]),
                );
                let after = std::fs::read_to_string(&args[4]).ok();
                json!({ "ok": res.is_ok(), "err": res.err(), "after": after })
            }
            "trash" => {
                let file = Path::new(&args[1]);
                let id_before = disk::id(file);
                let res = disk::trash(file);
                let (landed, info_text, found, found_skip) = match &res {
                    Ok(landed) => {
                        let info = landed.parent().and_then(|p| p.parent()).map(|r| {
                            r.join("info").join(format!(
                                "{}.trashinfo",
                                landed.file_name().unwrap().to_string_lossy()
                            ))
                        });
                        let text = info.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
                        let found = id_before
                            .and_then(|id| disk::find_in_trash(id, file, |_| false))
                            .map(|p| p.to_string_lossy().into_owned());
                        let found_skip = id_before
                            .and_then(|id| disk::find_in_trash(id, file, |p| p == landed))
                            .map(|p| p.to_string_lossy().into_owned());
                        (
                            Some(landed.to_string_lossy().into_owned()),
                            text,
                            found,
                            found_skip,
                        )
                    }
                    Err(_) => (None, None, None, None),
                };
                json!({
                    "ok": res.is_ok(),
                    "err": res.err(),
                    "landed": landed,
                    "trashinfo": info_text,
                    "found": found,
                    "found_skip": found_skip,
                })
            }
            "trash-list" => {
                let home = Path::new(&args[1]);
                let top = Path::new(&args[2]);
                let vtrashes: Vec<String> = disk::volume_trashes(top)
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let in_vol: Vec<bool> = vtrashes
                    .iter()
                    .map(|p| disk::in_volume_trash(Path::new(p)))
                    .collect();
                let mut all_trashes = vec![home.to_path_buf()];
                all_trashes.extend(disk::volume_trashes(top));
                let items = ops::trash_items(&all_trashes).map(|list| {
                    list.into_iter()
                        .map(|it| it.path.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                });
                json!({
                    "volume_trashes": vtrashes,
                    "in_volume_trash": in_vol,
                    "items_ok": items.as_ref().ok(),
                    "items_err": items.as_ref().err(),
                })
            }
            "forget-trashed" => {
                disk::forget_trashed(Path::new(&args[1]));
                json!({ "ok": true })
            }
            "bench-apps" => {
                let files: Vec<PathBuf> =
                    serde_json::from_str(&std::fs::read_to_string(&args[1])?)?;
                let theme_name = args.get(2).map(String::as_str).unwrap_or("breeze");
                let bases = vec![PathBuf::from("/usr/share/icons")];
                let pixmaps = vec![PathBuf::from("/usr/share/pixmaps")];
                let t_load = Instant::now();
                let mut order = Vec::new();
                let mut queue = vec![theme_name.to_owned()];
                while let Some(theme) = queue.pop() {
                    if order.contains(&theme) {
                        continue;
                    }
                    let inherits = bases
                        .iter()
                        .find_map(|b| {
                            std::fs::read_to_string(b.join(&theme).join("index.theme")).ok()
                        })
                        .and_then(|idx| {
                            idx.lines().find_map(|l| {
                                l.strip_prefix("Inherits=").map(|s| {
                                    s.split(',')
                                        .map(|t| t.trim().to_owned())
                                        .collect::<Vec<_>>()
                                })
                            })
                        })
                        .unwrap_or_default();
                    order.push(theme);
                    queue.extend(inherits.into_iter().rev());
                }
                for fb in ["Adwaita", "hicolor"] {
                    if !order.iter().any(|t| t == fb) {
                        order.push(fb.to_owned());
                    }
                }
                let mut icons: std::collections::HashMap<String, PathBuf> =
                    std::collections::HashMap::new();
                let consider =
                    |path: &Path, map: &mut std::collections::HashMap<String, (u32, PathBuf)>| {
                        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                            return;
                        };
                        if stem.ends_with("-symbolic") {
                            return;
                        }
                        let rank = match path.extension().and_then(|e| e.to_str()) {
                            Some("svg") => u32::MAX,
                            Some("png") => path
                                .ancestors()
                                .skip(1)
                                .take(2)
                                .find_map(|d| {
                                    d.file_name()?
                                        .to_str()?
                                        .split(['x', '@'])
                                        .next()?
                                        .parse::<u32>()
                                        .ok()
                                })
                                .unwrap_or(1),
                            _ => return,
                        };
                        match map.get_mut(stem) {
                            Some((best, kept)) if rank > *best => {
                                *best = rank;
                                *kept = path.to_path_buf();
                            }
                            None => {
                                map.insert(stem.to_owned(), (rank, path.to_path_buf()));
                            }
                            _ => {}
                        }
                    };
                for theme in &order {
                    let mut found = std::collections::HashMap::new();
                    for base in &bases {
                        let mut stack = vec![(base.join(theme), 0u8)];
                        while let Some((dir, depth)) = stack.pop() {
                            let Ok(rd) = std::fs::read_dir(&dir) else {
                                continue;
                            };
                            for item in rd.filter_map(Result::ok) {
                                let p = item.path();
                                let is_dir = item
                                    .file_type()
                                    .is_ok_and(|k| k.is_dir() || (k.is_symlink() && p.is_dir()));
                                if is_dir {
                                    if depth < 3
                                        && p.file_name().and_then(|n| n.to_str())
                                            != Some("symbolic")
                                    {
                                        stack.push((p, depth + 1));
                                    }
                                } else {
                                    consider(&p, &mut found);
                                }
                            }
                        }
                    }
                    for (name, (_, p)) in found {
                        icons.entry(name).or_insert(p);
                    }
                }
                let mut unthemed = std::collections::HashMap::new();
                for dir in bases.iter().chain(&pixmaps) {
                    if let Ok(rd) = std::fs::read_dir(dir) {
                        for item in rd.filter_map(Result::ok) {
                            let p = item.path();
                            if p.is_file() {
                                consider(&p, &mut unthemed);
                            }
                        }
                    }
                }
                for (name, (_, p)) in unthemed {
                    icons.entry(name).or_insert(p);
                }
                let theme_load_us = t_load.elapsed().as_micros() as u64;

                let t0 = Instant::now();
                let mut icon_hits = 0usize;
                for f in &files {
                    if apps::icon_names(f).iter().any(|n| icons.contains_key(n)) {
                        icon_hits += 1;
                    }
                }
                let icons_us = t0.elapsed().as_micros() as u64;

                let t1 = Instant::now();
                let mut app_hits = 0usize;
                for f in &files {
                    app_hits += apps::can_open(f).len();
                    if apps::default_for(f).is_some() {
                        app_hits += 1;
                    }
                }
                let apps_us = t1.elapsed().as_micros() as u64;
                json!({
                    "count": files.len(),
                    "theme_entries": icons.len(),
                    "theme_load_us": theme_load_us,
                    "icon_hits": icon_hits,
                    "icons_us": icons_us,
                    "app_hits": app_hits,
                    "apps_us": apps_us,
                })
            }
            other => return Err(format!("unknown subcommand: {other}").into()),
        };
        println!("{out}");
        Ok(())
    }
}
