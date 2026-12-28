//! Synthetic data only. No config file, Win32 dialogs, user folders or
//! clipboard access is needed to validate the migration boundary.
use super::*;

fn fly() -> Value {
    json!({
        "app":"fly-island","formatVersion":1,"appVersion":"3.7.1","exportedAt":"2026-12-02T12:10:25.450Z",
        "localStorage":{
            "fly-island-settings":json!({
                "colorScheme":"system","material":"frostedGlass","collapsedAutoWidth":true,
                "collapsedAutoWidthMax":283,"collapsedWidth":360,"autoTuck":true,
                "tuckStyle":"line","gameDoNotDisturb":true,"collapsedShowCover":true,
                "agentShowCodex":true,"agentApproveOnIsland":true,"messageAutoExpand":true,
                "islandBackgroundColor":"untrusted","customTodoIconSvg":"<not-used>"
            }).to_string(),
            "fly-island-current-date":"2026-12-02",
            "fly-island-todos":json!([{"title":"样例任务","completed":true}]).to_string(),
            "fly-island-scheduled-todos":json!([{"title":"Next","date":"2027-01-04"}]).to_string(),
            "fly-island-daily-note":"Notebook",
            "fly-island-archives":json!([{"date":"2025-01-01","dailyNote":"archived"}]).to_string(),
            "fly-island-off-work-countdown":json!({"monthlySalary":1234}).to_string(),
            "fly-island-screenshot-settings":json!({"recordingEnabled":true,"recordingShortcut":"Alt+F11","shortcut":"A","shortcutEnabled":true}).to_string(),
            "fly-island-translation-settings":json!({"shortcut":"Ctrl+Shift+V","shortcutEnabled":true,"token":"not-imported"}).to_string(),
            "fly-island-music-shortcuts":json!({"previous":"Ctrl+F1","next":"Ctrl+F2","playPause":"Space"}).to_string(),
            "fly-island-some-future-feature":"untrusted"
        },
        "files":{
            "launchAtStartup":true,
            "agents":{"codex":true,"claudeCode":true,"replyMarker":true},
            "plugins":{"developerMode":true,"indexUrl":"https://example.invalid","installed":[
                {"id":"example","version":"1.0.0","enabled":true,"settings":{"token":"rejected"}}]},
            "clipboard":{"settings":{"enabled":true,"captureImages":true,"shortcut":"Alt+C","shortcutEnabled":true},
                "history":{"items":[{"text":"not-imported"}],"images":{}}},
            "data":{"file-shelf.json":{"items":[
                {"path":"C:\\Docs\\report.pdf"},{"path":"C:\\Docs\\tool.exe"},
                {"path":"\\\\server\\share\\sample.txt"},{"path":"C:\\docs\\REPORT.pdf"}
            ]}},
            "assets":{}
        }
    })
}

#[test]
fn importing_never_enables_listeners_or_loads_credentials() {
    let data = json!({"version":1,"format":"WinDock.Island","preferences":{"look":"light","agents":true,"notifications":true,"token":"sample","key_main":"A"}});
    assert_eq!(format::parse(&data).unwrap().settings, json!({"look":"light"}));
    assert!(format::parse(&json!({"preferences":{"enabled":true}})).is_none());
    let current = json!({"guide":"completed","enabled":true,"agents":false,"quiet":false,"token":"local"});
    let parsed = format::parse(&fly()).unwrap();
    let (next, preview) = merge(&current, &parsed, false).unwrap();
    assert_eq!(
        next,
        json!({"guide":"completed","enabled":true,"quiet":true,"agents":false,"token":"local","look":"auto","width":283,"glass":true,"panel_material":1,"idle":0,"music_cover":true})
    );
    assert!(!preview.join("\n").contains("local"));
    assert!(!preview.join("\n").contains("not-imported"));
    assert!(next.get("key_clipboard").is_none());
    assert!(next.get("clipboard").is_none());
    assert!(next.get("approvals").is_none());
    assert!(next.get("history").is_none());
}

#[test]
fn released_format_uses_nested_serialized_settings_and_opt_in_local_references() {
    let data = format::parse(&fly()).unwrap();
    assert!(data.fly && data.has_tools());
    assert_eq!(data.transfer.tasks.len(), 2);
    assert_eq!(
        data.transfer.tasks[0],
        (
            Some(crate::island::tools::Day(2026, 12, 2)),
            "样例任务".to_owned(),
            true
        )
    );
    assert_eq!(data.transfer.notes.len(), 1);
    assert_eq!(data.transfer.notes[0].1, "Notebook");
    assert_eq!(data.transfer.shelf, vec![r"C:\Docs\report.pdf"]);
    assert_eq!(data.skipped, 2);
    let (all, _) = merge(&json!({}), &data, true).unwrap();
    assert_eq!(all["key_clipboard"], "Alt+C");
    assert_eq!(all["key_record"], "Alt+F11");
    assert_eq!(all["key_translate"], "Ctrl+Shift+V");
    assert_eq!(all["key_previous"], "Ctrl+F1");
    assert_eq!(all["key_next"], "Ctrl+F2");
    assert!(all.get("key_play").is_none());
    assert!(all.get("key_capture").is_none());
}

#[test]
fn archive_identity_structure_and_file_names_are_checked_before_reading_settings() {
    assert!(format::parse(&json!({"data":{"settings":{"colorScheme":"light"}}})).is_none());
    for (key, value) in [
        ("app", json!("unknown")),
        ("formatVersion", json!(2)),
        ("exportedAt", json!("2026-02-29T00:00:00Z")),
        ("appVersion", json!("3.8.0")),
        (
            "localStorage",
            json!({"fly-island-settings":{"colorScheme":"dark"}}),
        ),
        ("files", json!({})),
        ("encrypted", json!(true)),
    ] {
        let mut candidate = fly();
        candidate[key] = value;
        assert!(format::parse(&candidate).is_none(), "{key}");
    }
    let mut candidate = fly();
    candidate["files"]["data"]["../settings.json"] = json!({});
    assert!(format::parse(&candidate).is_none());
    let mut candidate = fly();
    candidate["files"]["assets"]["sound-packs/test/a.exe"] = json!("abcdef");
    assert!(format::parse(&candidate).is_none());
    let mut candidate = fly();
    candidate["localStorage"]["fly-island-settings"] = json!("{malformed");
    assert!(format::parse(&candidate).is_none());
}

#[test]
fn local_rollback_restores_absent_keys_but_retains_personal_choices() {
    let first = json!({"look":"dark","guide":"completed","agents":true,"mail":true,"system_record_mic":true,"key_main":"Alt+K","calendar_city":"Secret"});
    let recovery = document(&first, true);
    assert_eq!(recovery["preferences"], json!({"look":"dark","key_main":"Alt+K"}));
    let bytes = serde_json::to_vec(&recovery).unwrap();
    assert!(parse_bytes(&bytes, false).is_err());
    let parsed = parse_bytes(&bytes, true).unwrap();
    let (restored,_)=merge(&json!({"look":"light","guide":"completed","agents":false,"mail":false,"width":324,"key_next":"Ctrl+K"}),&parsed,true).unwrap();
    assert_eq!(
        restored,
        json!({"look":"dark","key_main":"Alt+K","guide":"completed","agents":false,"mail":false})
    );
}

#[test]
fn import_keeps_only_local_document_references_and_never_probes_paths() {
    for illegal in [
        r"\\unc\share\name.txt",
        r"\\?\C:\file.pdf",
        r"C:\..\Windows\tool.exe",
        r"C:\note.txt:hidden",
        r"C:\CON.doc",
        r"C:\Dir\app.EXE",
        r"C:\launch.lnk",
        r"D:\url.url",
        "file:///C:/tmp",
        r"C:\invisible.ps1",
        r"C:\w.cmd ",
        r"C:\.",
    ] {
        assert!(!format::shelf_path(illegal), "{illegal}");
    }
    for path in [r"C:\Docs\one.pdf", r"D:\报告\2026 年.docx"] {
        assert!(format::shelf_path(path));
    }
}

#[test]
fn malformed_oversize_and_bom_inputs_are_bounded() {
    assert!(parse_bytes(&[0xff, 0xff], false).is_err());
    assert!(parse_bytes(&vec![b' '; LIMIT as usize + 1], false).is_err());
    let mut bytes = vec![0xef, 0xbb, 0xbf];
    bytes.extend(serde_json::to_vec(&fly()).unwrap());
    assert!(parse_bytes(&bytes, false).is_ok());
}

#[test]
fn home_layout_and_detached_window_round_trip_without_positions_or_access() {
    use crate::island::state::{tool_name, TOOLS};
    let custom = TOOLS
        .iter()
        .rev()
        .map(|&page| tool_name(page))
        .collect::<Vec<_>>();
    let original = json!({
        "order":"work","custom_order":custom,"popout_top":true,"popout_width":760,
        "popout_position":{"x":30,"y":95},"popout_x":24,"clipboard":true,
        "agents":true,"approvals":true,"calendar_city":"private","token":"not-exported"
    });
    let encoded = document(&original, false);
    assert_eq!(
        encoded["preferences"],
        json!({
            "order":"work","custom_order":custom,"popout_top":true,"popout_width":760,
            "look":"auto","panel_material":3,"glass":null
        })
    );
    let parsed = format::parse(&encoded).unwrap();
    let original_target =
        json!({"custom_order":["calendar"],"popout_top":false,"popout_width":420,"agents":false});
    let (next, changes) = merge(&original_target, &parsed, true).unwrap();
    assert_eq!(next["custom_order"], json!(custom));
    assert_eq!(next["popout_width"], 760);
    assert_eq!(next["popout_top"], true);
    assert_eq!(next["agents"], false);
    let preview = changes.join("\n");
    assert!(preview.contains(display_key("custom_order")));
    assert!(preview.contains(TOOLS.last().unwrap().label()));
    assert!(preview.contains("420 → 760"));
    assert!(!preview.contains("private"));
    let rollback = format::parse(&document(&original_target, true)).unwrap();
    assert_eq!(merge(&next, &rollback, true).unwrap().0, original_target);
}

#[test]
fn invalid_orders_and_detached_preferences_reject_the_whole_layout() {
    for (key, bad) in [
        ("custom_order", json!(["unknown"])),
        ("custom_order", json!(["music", "music"])),
        ("custom_order", json!(["shelf", 7])),
        ("custom_order", json!("storage")),
        ("custom_order", Value::Null),
        ("popout_width", json!(419)),
        ("popout_width", json!(761)),
        ("popout_width", json!(554.5)),
        ("popout_width", json!("544")),
        ("popout_top", json!(1)),
        ("popout_top", json!("true")),
        ("panel_material", json!(4)),
        ("panel_material", json!(-1)),
        ("panel_material", json!("3")),
        ("panel_material", Value::Null),
        ("glass", json!(1)),
        ("glass", json!("false")),
        ("glass", Value::Null),
    ] {
        let mut input = json!({"format":"WinDock.Island","version":1,"preferences":{"look":"dark"}});
        input["preferences"][key] = bad;
        assert!(format::parse(&input).is_none(), "{key}");
        assert!(format::public_settings(&input["preferences"]).get(key).is_none());
    }
}

#[test]
fn native_export_preserves_automatic_manual_and_independent_capsule_modes() {
    let target = json!({"look":"dark","panel_material":1,"glass":false,"clipboard":false,"unknown":18});
    for material in [None, Some(0), Some(1), Some(2), Some(3)] {
        for glass in [None, Some(false), Some(true)] {
            let mut src = json!({});
            if let Some(id) = material {
                src["panel_material"] = json!(id);
            }
            if let Some(enabled) = glass {
                src["glass"] = json!(enabled);
            }
            let doc = document(&src, false);
            let prefs = &doc["preferences"];
            assert_eq!(prefs["look"], "auto");
            assert_eq!(prefs["panel_material"], material.unwrap_or(3));
            assert_eq!(prefs.get("glass"), Some(&json!(glass)));
            let parsed = format::parse(&doc).unwrap();
            let (result, preview) = merge(&target, &parsed, true).unwrap();
            assert_eq!(theme::material_choice(&result), theme::material_choice(&src));
            assert_eq!(result["glass"].as_bool(), glass);
            assert_eq!(result.get("glass").is_none(), glass.is_none());
            assert_eq!(theme::translucent(&result), theme::translucent(&src));
            assert_eq!(result["look"], "auto");
            assert_eq!(result["clipboard"], false);
            assert_eq!(result["unknown"], 18);
            if material.unwrap_or(3) == 3 {
                assert!(preview.join("\n").contains(t("Follow WinDock")));
            }
            let undo = format::parse(&document(&target, true)).unwrap();
            assert_eq!(merge(&result, &undo, true).unwrap().0, target);
        }
    }
}

#[test]
fn old_partial_backups_preserve_omitted_preferences_and_recovery_restores_absence() {
    let current = json!({"panel_material":0,"look":"light","glass":false,"music":true});
    let old = json!({"format":"WinDock.Island","version":1,"preferences":{"panel_material":1}});
    let parsed = format::parse(&old).unwrap();
    let (legacy, preview) = merge(&current, &parsed, true).unwrap();
    assert_eq!(
        legacy,
        json!({"panel_material":1,"look":"light","glass":false,"music":true})
    );
    assert!(!preview.join("\n").contains(display_key("glass")));
    let absent = json!({"music":true});
    let undo = format::parse(&document(&absent, true)).unwrap();
    assert_eq!(merge(&legacy, &undo, true).unwrap().0, absent);
    let (changed, preview) = merge(&json!({"panel_material":0}), &parsed, true).unwrap();
    assert!(theme::translucent(&changed));
    assert!(preview.join("\n").contains(display_key("glass")));
    assert!(
        format::parse(&json!({"format":"WinDock.Island","version":1,"preferences":{"glass":null}})).is_none()
    );
}

#[test]
fn explicit_empty_order_restores_the_preset_and_partial_order_is_supported() {
    assert!(format::valid_order(&json!([])));
    assert!(format::valid_order(&json!(["tasks", "shelf"])));
    let preset = json!({"order":"media","custom_order":null,"popout_width":420});
    let doc = document(&preset, false);
    assert_eq!(doc["preferences"]["custom_order"], json!([]));
    let restored = merge(
        &json!({"custom_order":["storage"]}),
        &format::parse(&doc).unwrap(),
        true,
    )
    .unwrap()
    .0;
    assert_eq!(restored["custom_order"], json!([]));
    assert_eq!(restored["order"], "media");
    assert_eq!(restored["popout_width"], 420);
    assert_eq!(
        display_value("custom_order", &json!(["untrusted fragment"])),
        t("Use preset order")
    );
}
