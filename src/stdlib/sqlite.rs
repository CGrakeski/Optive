//! `std.sqlite`：脚本侧文件 / 内存数据库。不碰宿主 `index.db`。

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{params_from_iter, types::ValueRef, Connection};

use crate::error::RuntimeError;
use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Num, Value, ValueKey};
use crate::vm::Vm;
use crate::Result;

use super::{expect_arity, expect_text, named_builtin, submodule};

pub(super) fn build_sqlite_module() -> Shared<ModuleObject> {
    submodule("sqlite", &[("open", named_builtin("open", sqlite_open))])
}

fn sqlite_open(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("open", args, 1)?;
    let path = expect_text("open", args, 0)?;
    let checked = if path == ":memory:" {
        std::path::PathBuf::from(&path)
    } else if vm.caps.fs_restricted() {
        return Err(RuntimeError::io_err(
            "sqlite.open: file databases are disabled in sandbox because SQLite cannot open an \
             already-authorized file handle; use ':memory:'",
        ));
    } else {
        std::path::PathBuf::from(&path)
    };
    let restricted = vm.caps.fs_restricted();
    let Some(conn) = vm.run_blocking(move || {
        let conn = Connection::open(&checked)
            .map_err(|e| RuntimeError::io_err(format!("sqlite.open {}: {e}", checked.display())))?;
        if restricted {
            let _ = conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true);
            install_sandbox_authorizer(&conn);
        }
        Ok(conn)
    })?
    else {
        return Ok(Value::None);
    };
    Ok(wrap_db(conn))
}

/// 沙箱里 SQLite 仍可能经 ATTACH / VACUUM INTO / 危险 PRAGMA 自己打开文件。
fn install_sandbox_authorizer(conn: &Connection) {
    conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::CreateVtable { .. } | AuthAction::DropVtable { .. } => Authorization::Deny,
        AuthAction::Function { function_name } => {
            if function_name.eq_ignore_ascii_case("load_extension") {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }
        AuthAction::Pragma {
            pragma_name,
            pragma_value,
        } => sandbox_pragma_auth(pragma_name, pragma_value),
        // SQLITE_COPY (0)：部分版本的 VACUUM INTO 走此码而非 Attach。
        AuthAction::Unknown { code: 0, .. } => Authorization::Deny,
        _ => Authorization::Allow,
    }));
}

fn sandbox_pragma_auth(pragma_name: &str, pragma_value: Option<&str>) -> Authorization {
    let name = pragma_name.to_ascii_lowercase();
    match name.as_str() {
        "temp_store_directory" | "key" | "rekey" | "hexkey" | "textkey" | "activate_extensions" => {
            Authorization::Deny
        }
        "journal_mode" => match pragma_value.map(str::to_ascii_lowercase) {
            None => Authorization::Allow,
            Some(v) if matches!(v.as_str(), "memory" | "off" | "delete") => Authorization::Allow,
            Some(_) => Authorization::Deny,
        },
        _ => Authorization::Allow,
    }
}

enum DbResult {
    Unit,
    Count(usize),
    State(bool),
    Rows(Vec<String>, Vec<Vec<rusqlite::types::Value>>),
}

fn wrap_db(conn: Connection) -> Value {
    let inner = Arc::new(Mutex::new(Some(conn)));
    let queue = Arc::new(crate::runtime::io_pool::SerialQueue::default());
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut api = HashMap::new();
    for name in [
        "execute",
        "query",
        "execute_batch",
        "begin",
        "commit",
        "rollback",
        "in_transaction",
        "close",
    ] {
        let handle = inner.clone();
        let queue = queue.clone();
        let closed = closed.clone();
        api.insert(
            name.to_string(),
            Value::builtin(name, move |vm, args| {
                let (sql, binds) = match name {
                    "execute" | "query" => {
                        if args.is_empty() || args.len() > 2 {
                            return Err(RuntimeError::type_err(format!(
                                "{name} requires (sql) or (sql, params)"
                            )));
                        }
                        (
                            expect_text(name, args, 0)?,
                            if args.len() == 2 {
                                sql_params(&args[1])?
                            } else {
                                Vec::new()
                            },
                        )
                    }
                    "execute_batch" => {
                        expect_arity(name, args, 1)?;
                        (expect_text(name, args, 0)?, Vec::new())
                    }
                    _ => {
                        expect_arity(name, args, 0)?;
                        (String::new(), Vec::new())
                    }
                };
                if name == "close" && !vm.has_native_wait() && queue.is_closing() {
                    loop {
                        vm.finish_cooperative_poll();
                        if closed.load(std::sync::atomic::Ordering::Acquire) {
                            return Ok(Value::None);
                        }
                        vm.coop_sleep_ms(2)?;
                        if vm.block_suspend {
                            return Ok(Value::None);
                        }
                    }
                }
                let handle = handle.clone();
                let closed = closed.clone();
                let Some(result) = vm.run_serial_blocking(&queue, name == "close", move || {
                    let mut guard = handle.lock();
                    if name == "close" {
                        guard.take();
                        closed.store(true, std::sync::atomic::Ordering::Release);
                        return Ok(DbResult::Unit);
                    }
                    let db = guard.as_mut().ok_or_else(|| {
                        RuntimeError::io_err(format!("{name}: database is closed"))
                    })?;
                    let failure = |e| RuntimeError::io_err(format!("{name}: {e}"));
                    match name {
                        "execute" => db
                            .execute(&sql, params_from_iter(binds.iter()))
                            .map(DbResult::Count)
                            .map_err(failure),
                        "query" => {
                            let mut stmt = db.prepare(&sql).map_err(failure)?;
                            let names: Vec<String> = stmt
                                .column_names()
                                .into_iter()
                                .map(str::to_string)
                                .collect();
                            let mut rows = stmt
                                .query(params_from_iter(binds.iter()))
                                .map_err(failure)?;
                            let mut output = Vec::new();
                            while let Some(row) = rows.next().map_err(failure)? {
                                let mut values = Vec::with_capacity(names.len());
                                for index in 0..names.len() {
                                    values.push(
                                        row.get::<_, rusqlite::types::Value>(index)
                                            .map_err(failure)?,
                                    );
                                }
                                output.push(values);
                            }
                            Ok(DbResult::Rows(names, output))
                        }
                        "in_transaction" => Ok(DbResult::State(!db.is_autocommit())),
                        _ => {
                            let statement = match name {
                                "begin" => "BEGIN",
                                "commit" => "COMMIT",
                                "rollback" => "ROLLBACK",
                                _ => &sql,
                            };
                            db.execute_batch(statement).map_err(failure)?;
                            Ok(DbResult::Unit)
                        }
                    }
                })?
                else {
                    return Ok(Value::None);
                };
                Ok(match result {
                    DbResult::Unit => Value::None,
                    DbResult::Count(n) => Value::Num(Num::Small(n as i64)),
                    DbResult::State(state) => Value::Bool(state),
                    DbResult::Rows(names, rows) => Value::List(Shared::new(
                        rows.into_iter()
                            .map(|row| {
                                let mut dict = DictMap::new();
                                for (name, value) in names.iter().zip(row) {
                                    dict.insert(
                                        ValueKey::Text(name.clone()),
                                        sql_value((&value).into()),
                                    );
                                }
                                Value::Dict(Shared::new(dict))
                            })
                            .collect(),
                    )),
                })
            }),
        );
    }
    Value::Module(Shared::new(ModuleObject {
        name: "SqliteDb".into(),
        exports: api,
        ..Default::default()
    }))
}

fn sql_params(v: &Value) -> Result<Vec<rusqlite::types::Value>> {
    let items = match v {
        Value::List(l) => l.borrow().clone(),
        Value::Tuple(t) => t.iter().cloned().collect(),
        _ => {
            return Err(RuntimeError::type_err(
                "sqlite params must be a list or tuple",
            ));
        }
    };
    items.iter().map(optive_to_sql).collect()
}

fn optive_to_sql(v: &Value) -> Result<rusqlite::types::Value> {
    Ok(match v {
        Value::None => rusqlite::types::Value::Null,
        Value::Bool(b) => rusqlite::types::Value::Integer(i64::from(*b)),
        Value::Num(n) => match n.to_i64() {
            Some(i) => rusqlite::types::Value::Integer(i),
            None => rusqlite::types::Value::Real(n.to_f64_checked().unwrap_or(0.0)),
        },
        Value::Text(s) => rusqlite::types::Value::Text(s.clone()),
        Value::Bytes(b) => rusqlite::types::Value::Blob(b.as_ref().clone()),
        other => {
            return Err(RuntimeError::type_err(format!(
                "unsupported sqlite param type: {}",
                other.type_name()
            )));
        }
    })
}

fn sql_value(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::None,
        ValueRef::Integer(i) => Value::Num(Num::Small(i)),
        ValueRef::Real(f) => num_rational::BigRational::from_float(f)
            .map(Num::from_rational)
            .map(Value::Num)
            .unwrap_or(Value::None),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Bytes(Arc::new(b.to_vec())),
    }
}
