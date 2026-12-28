//! Read only the fields required for the session list. These are local,
//! version-dependent application formats, not an invitation to read KV
//! stores wholesale. A locked or newer database is unavailable for this pass.
use super::model::{folder, short, stamp, Host, Key, Phase, Session, Source};
use serde_json::Value;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use std::sync::OnceLock;
use windows::core::{s, w};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type Ptr = *mut c_void;
type Columns = [String; 7];

struct Sqlite {
    open: unsafe extern "C" fn(*const c_char, *mut Ptr, i32, *const c_char) -> i32,
    close: unsafe extern "C" fn(Ptr) -> i32,
    prepare: unsafe extern "C" fn(Ptr, *const c_char, i32, *mut Ptr, *mut *const c_char) -> i32,
    step: unsafe extern "C" fn(Ptr) -> i32,
    read_only: unsafe extern "C" fn(Ptr) -> i32,
    text: unsafe extern "C" fn(Ptr, i32) -> *const u8,
    size: unsafe extern "C" fn(Ptr, i32) -> i32,
    finalize: unsafe extern "C" fn(Ptr) -> i32,
    limit: unsafe extern "C" fn(Ptr, i32, i32) -> i32,
}

impl Sqlite {
    fn system() -> Option<&'static Self> {
        static LIB: OnceLock<Option<Sqlite>> = OnceLock::new();
        LIB.get_or_init(|| unsafe {
            // SAFETY: WinSQLite3 is loaded only from System32. Its symbols
            // use the SQLite C ABI, and the DLL stays loaded for this process.
            let lib: HMODULE =
                LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            Some(Sqlite {
                open: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_open_v2"))?),
                close: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_close"))?),
                prepare: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_prepare_v2"))?),
                step: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_step"))?),
                read_only: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_stmt_readonly"))?),
                text: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_column_text"))?),
                size: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_column_bytes"))?),
                finalize: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_finalize"))?),
                limit: std::mem::transmute(GetProcAddress(lib, s!("sqlite3_limit"))?),
            })
        })
        .as_ref()
    }

    fn select(&self, path: &Path, sql: &'static CStr) -> Option<Vec<Columns>> {
        let path = CString::new(path.to_str()?).ok()?;
        let mut db = std::ptr::null_mut();
        let mut statement = std::ptr::null_mut();
        // SAFETY: all queries below have seven columns, fixed SQL and no
        // client-controlled expressions. Copy the result before stepping;
        // every early exit still runs finalize/close.
        unsafe {
            let read = (|| {
                const SQLITE_OPEN_READONLY: i32 = 1;
                if (self.open)(path.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) != 0 {
                    return None;
                }
                (self.limit)(db, 0, 8 * 1024 * 1024);
                if (self.prepare)(db, sql.as_ptr(), -1, &mut statement, std::ptr::null_mut()) != 0
                    || statement.is_null()
                    || (self.read_only)(statement) == 0
                {
                    return None;
                }
                let mut rows = Vec::new();
                while rows.len() < 48 {
                    match (self.step)(statement) {
                        100 => {
                            let mut result: Columns = Default::default();
                            for (i, column) in result.iter_mut().enumerate() {
                                let text = (self.text)(statement, i as i32);
                                if text.is_null() {
                                    continue;
                                }
                                let len = (self.size)(statement, i as i32);
                                if !(1..=8192).contains(&len) {
                                    continue;
                                }
                                *column =
                                    String::from_utf8_lossy(std::slice::from_raw_parts(text, len as usize))
                                        .into_owned();
                            }
                            rows.push(result);
                        }
                        101 => break,
                        _ => return None,
                    }
                }
                Some(rows)
            })();
            if !statement.is_null() {
                (self.finalize)(statement);
            }
            if !db.is_null() {
                (self.close)(db);
            }
            read
        }
    }
}

// Column order is always ID, title, last activity, state, project, model,
// turn marker. There is deliberately no transcript or auth column.
fn query(source: Source) -> Option<&'static CStr> {
    Some(match source {
        Source::Cursor => c"SELECT h.composerId,
            json_extract(CAST(h.value AS TEXT),'$.name'),
            coalesce(h.recency,h.lastUpdatedAt,h.createdAt),
            CASE WHEN json_extract(CAST(h.value AS TEXT),'$.hasBlockingPendingActions')
                 THEN 'waiting' ELSE json_extract(CAST(k.value AS TEXT),'$.status') END,
            NULL, json_extract(CAST(k.value AS TEXT),'$.modelConfig.modelName'), NULL
            FROM composerHeaders h LEFT JOIN cursorDiskKV k ON k.key = 'composerData:' || h.composerId
            WHERE ifnull(h.isArchived,0)=0 AND ifnull(h.isSubagent,0)=0 ORDER BY 3 DESC LIMIT 24",
        Source::Antigravity => c"SELECT conversation_id,title,last_modified_time,status,workspace_uris,NULL,last_user_input_time
            FROM conversation_summaries WHERE ifnull(nesting_depth,0)=0 AND ifnull(parent_conversation_id,'')=''
            ORDER BY last_modified_time DESC LIMIT 48",
        Source::Hermes => c"SELECT s.id,coalesce(s.title,s.display_name),
            coalesce(s.last_activity_at,s.started_at),
            CASE WHEN s.ended_at IS NOT NULL THEN 'done' ELSE
                (SELECT CASE WHEN m.role IN ('tool','user') OR ifnull(m.tool_calls,'') NOT IN ('','[]','null')
                    THEN 'running' WHEN m.role='assistant' THEN 'done' ELSE NULL END
                 FROM messages m WHERE m.session_id=s.id ORDER BY m.id DESC LIMIT 1) END,
            s.cwd,s.model,(SELECT max(timestamp) FROM messages WHERE session_id=s.id AND role='user')
            FROM sessions s WHERE s.parent_session_id IS NULL AND ifnull(s.archived,0)=0 AND ifnull(s.hidden,0)=0
            ORDER BY 3 DESC LIMIT 24",
        Source::MiniMax => c"SELECT session_id,title,updated_at_ms,status,workspace_dir,NULL,NULL
            FROM local_runtime_sessions WHERE cast(archived AS INTEGER)=0 ORDER BY updated_at_ms DESC LIMIT 24",
        _ => return None,
    })
}

fn parse(source: Source, cols: Columns) -> Option<Session> {
    let [id, title, time, state, path, model, turn] = cols;
    let mut row = Session::new(Key::new(source, &id)?);
    row.updated = stamp(&Value::String(time.clone())).or_else(|| {
        let seconds = time.parse::<f64>().ok()?;
        (seconds.is_finite() && (1.0..10_000_000_000.0).contains(&seconds)).then_some(seconds as i64)
    })?;
    row.title = short(&title, 120);
    row.project = if source == Source::Antigravity {
        serde_json::from_str::<Vec<String>>(&path)
            .ok()
            .and_then(|paths| {
                paths
                    .into_iter()
                    .find(|v| v.starts_with("file:///"))
                    .map(|p| folder(&p.replace("%20", " ")))
            })
            .unwrap_or_default()
    } else {
        folder(&path)
    };
    row.model = short(&model, 64);
    row.turn = short(&turn, 96);
    row.user_turn = true;
    row.host = if source == Source::Hermes {
        Host::Terminal
    } else {
        Host::Desktop
    };
    row.phase = match state.to_ascii_lowercase().as_str() {
        "waiting" | "pending_approval" | "awaiting_input" | "needs_input" | "waiting_for_user" => {
            Phase::Waiting
        }
        "processing" | "generating" | "running" | "busy" | "active" | "in_progress" => Phase::Running,
        "completed" | "complete" | "finished" | "done" | "success" => Phase::Done,
        "failed" | "error" => Phase::Failed,
        s if source == Source::Antigravity && (s.contains("waiting") || s.contains("approval")) => {
            Phase::Waiting
        }
        s if source == Source::Antigravity && (s.contains("running") || s.contains("in_progress")) => {
            Phase::Running
        }
        s if source == Source::Antigravity && (s.ends_with("_idle") || s.ends_with("_completed")) => {
            Phase::Done
        }
        _ => Phase::Idle,
    };
    Some(row)
}

pub(super) fn sessions(source: Source, path: &Path) -> Option<Vec<Session>> {
    let sqlite = Sqlite::system()?;
    let rows = sqlite.select(path, query(source)?).or_else(|| {
        if source != Source::Hermes {
            return None;
        }
        // Older Hermes versions did not record cwd or separate activity times.
        sqlite.select(
            path,
            c"SELECT id,title,started_at,CASE WHEN ended_at IS NOT NULL THEN 'done' END,NULL,model,NULL
            FROM sessions ORDER BY started_at DESC LIMIT 24",
        )
    })?;
    Some(rows.into_iter().filter_map(|row| parse(source, row)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_local_db_times_and_does_not_treat_unknown_status_as_running() {
        let row = parse(
            Source::Antigravity,
            [
                "a",
                "Session",
                "1800000000123",
                "CASCADE_STATUS_RUNNING",
                r#"["file:///d%3A/Workspace/River%20App"]"#,
                "",
                "turn1",
            ]
            .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(row.updated, 1_800_000_000);
        assert_eq!(row.project, "River App");
        assert_eq!(row.phase, Phase::Running);
        let row = parse(
            Source::Hermes,
            ["b", "", "1800000000.9", "unknown", "", "", ""].map(str::to_owned),
        )
        .unwrap();
        assert_eq!(row.phase, Phase::Idle);
    }
}
