//! Invoke user-defined **read-only** Redis Functions from JSONPath filters.
//!
//! Unknown filter function names (that are not built-in JSONPath functions such
//! as `length`, `match`, …) are dispatched via `FCALL_RO` with `numkeys = 0`.
//! Each evaluated argument is passed as a JSON-encoded string in `ARGV`.
//!
//! See `docs/docs/jsonpath-ro-functions.md` for usage, limitations and examples.

use json_path::{take_ro_function_error, with_ro_function_caller, RoFunctionCaller};
use redis_module::redisvalue::RedisValueKey;
use redis_module::{Context, RedisError, RedisResult, RedisValue};
use serde_json::Value;

/// Build a RO-function caller bound to the given Redis module context.
///
/// The caller serializes each argument with `serde_json` and invokes:
/// `FCALL_RO <name> 0 <arg0-json> <arg1-json> …`
fn make_fcall_ro_caller(ctx: &Context) -> RoFunctionCaller {
    // `Context` is a thin wrapper around a raw pointer that is valid for the
    // duration of the command. Re-create it inside the closure from the same
    // pointer so the closure is `'static` (required by `RoFunctionCaller`).
    let ctx_ptr = ctx.ctx;
    Box::new(move |name: &str, args: &[Value]| -> Result<Option<Value>, String> {
        let ctx = Context::new(ctx_ptr);
        let mut call_args: Vec<String> = Vec::with_capacity(2 + args.len());
        call_args.push(name.to_string());
        call_args.push("0".to_string()); // numkeys — functions receive values only via ARGV
        for a in args {
            call_args.push(a.to_string());
        }
        let arg_refs: Vec<&str> = call_args.iter().map(String::as_str).collect();
        match ctx.call("FCALL_RO", arg_refs.as_slice()) {
            Ok(reply) => Ok(redis_value_to_json(&reply)),
            Err(e) => Err(format!("FCALL_RO {name}: {e}")),
        }
    })
}

fn key_to_string(k: &RedisValueKey) -> Option<String> {
    match k {
        RedisValueKey::Integer(i) => Some(i.to_string()),
        RedisValueKey::String(s) => Some(s.clone()),
        RedisValueKey::BulkString(bytes) => String::from_utf8(bytes.clone()).ok(),
        RedisValueKey::BulkRedisString(rs) => rs.try_as_str().ok().map(str::to_string),
        RedisValueKey::Bool(b) => Some(b.to_string()),
    }
}

fn key_to_json(k: &RedisValueKey) -> Option<Value> {
    match k {
        RedisValueKey::Integer(i) => Some(Value::from(*i)),
        RedisValueKey::String(s) => Some(Value::String(s.clone())),
        RedisValueKey::BulkString(bytes) => {
            String::from_utf8(bytes.clone()).ok().map(Value::String)
        }
        RedisValueKey::BulkRedisString(rs) => rs
            .try_as_str()
            .ok()
            .map(|s| Value::String(s.to_string())),
        RedisValueKey::Bool(b) => Some(Value::Bool(*b)),
    }
}

/// Convert a Redis reply into a JSON value used inside the filter engine.
///
/// Bulk / simple strings are first attempted as JSON; if that fails they are
/// treated as plain JSON strings. Integers, floats, booleans and null map
/// directly. Nested arrays/maps become JSON arrays/objects.
fn redis_value_to_json(v: &RedisValue) -> Option<Value> {
    match v {
        RedisValue::Null | RedisValue::NoReply => Some(Value::Null),
        RedisValue::Integer(i) => Some(Value::from(*i)),
        RedisValue::Float(f) => serde_json::Number::from_f64(*f).map(Value::Number),
        RedisValue::Bool(b) => Some(Value::Bool(*b)),
        RedisValue::SimpleString(s) | RedisValue::BulkString(s) => {
            Some(serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone())))
        }
        RedisValue::SimpleStringStatic(s) => {
            Some(serde_json::from_str(s).unwrap_or_else(|_| Value::String((*s).to_string())))
        }
        RedisValue::BulkRedisString(rs) => {
            let s = rs.try_as_str().ok()?.to_string();
            Some(serde_json::from_str(&s).unwrap_or(Value::String(s)))
        }
        RedisValue::StringBuffer(bytes) => {
            let s = String::from_utf8(bytes.clone()).ok()?;
            Some(serde_json::from_str(&s).unwrap_or(Value::String(s)))
        }
        RedisValue::BigNumber(s) => {
            if let Ok(n) = s.parse::<i64>() {
                Some(Value::from(n))
            } else if let Ok(f) = s.parse::<f64>() {
                serde_json::Number::from_f64(f).map(Value::Number)
            } else {
                Some(Value::String(s.clone()))
            }
        }
        RedisValue::Array(items) => {
            let mut arr = Vec::with_capacity(items.len());
            for it in items {
                arr.push(redis_value_to_json(it)?);
            }
            Some(Value::Array(arr))
        }
        RedisValue::Map(map) => {
            let mut obj = serde_json::Map::new();
            for (k, val) in map {
                obj.insert(key_to_string(k)?, redis_value_to_json(val)?);
            }
            Some(Value::Object(obj))
        }
        RedisValue::OrderedMap(map) => {
            let mut obj = serde_json::Map::new();
            for (k, val) in map {
                obj.insert(key_to_string(k)?, redis_value_to_json(val)?);
            }
            Some(Value::Object(obj))
        }
        RedisValue::Set(items) => {
            let mut arr = Vec::with_capacity(items.len());
            for it in items {
                arr.push(key_to_json(it)?);
            }
            Some(Value::Array(arr))
        }
        RedisValue::OrderedSet(items) => {
            let mut arr = Vec::with_capacity(items.len());
            for it in items {
                arr.push(key_to_json(it)?);
            }
            Some(Value::Array(arr))
        }
        RedisValue::VerbatimString((_, bytes)) => {
            let s = String::from_utf8(bytes.clone()).ok()?;
            Some(serde_json::from_str(&s).unwrap_or(Value::String(s)))
        }
        RedisValue::StaticError(_) => None,
    }
}

/// Run `f` with `FCALL_RO` wired into the JSONPath engine for this command, then
/// surface any RO-function error as a Redis error.
pub fn with_jsonpath_ro_functions<R>(
    ctx: &Context,
    f: impl FnOnce() -> RedisResult<R>,
) -> RedisResult<R> {
    let caller = make_fcall_ro_caller(ctx);
    let result = with_ro_function_caller(caller, f);
    if let Some(err) = take_ro_function_error() {
        return Err(RedisError::String(format!("ERR {err}")));
    }
    result
}
