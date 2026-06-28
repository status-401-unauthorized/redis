//! Tests for user-defined read-only functions in JSONPath filters.
//!
//! These tests install a mock `RoFunctionCaller` (standing in for `FCALL_RO`)
//! and verify that unknown function names are dispatched, built-ins still win,
//! errors abort via `take_ro_function_error`, and missing callers keep the
//! previous "Nothing" behaviour.

use json_path::{
    calc_once, calc_once_projection, compile, take_ro_function_error, with_ro_function_caller,
    RoFunctionCaller,
};
use serde_json::{json, Value};

fn setup_caller<F>(f: F) -> RoFunctionCaller
where
    F: FnMut(&str, &[Value]) -> Result<Option<Value>, String> + 'static,
{
    Box::new(f)
}

#[test]
fn unknown_function_without_caller_is_nothing() {
    let q = compile("$.items[?(unknown(@.x) == 1)]").unwrap();
    let doc = json!({"items": [{"x": 1}, {"x": 2}]});
    let res = calc_once(q, &doc);
    assert!(res.is_empty(), "no caller => Nothing => no matches");
    assert!(take_ro_function_error().is_none());
}

#[test]
fn user_function_filters_array_elements() {
    let caller = setup_caller(|name, args| {
        assert_eq!(name, "is_even");
        let n = args[0].as_i64().unwrap();
        Ok(Some(Value::Bool(n % 2 == 0)))
    });
    let doc = json!({"items": [{"n": 1}, {"n": 2}, {"n": 3}, {"n": 4}]});
    let res = with_ro_function_caller(caller, || {
        let q = compile("$.items[?(is_even(@.n) == true)]").unwrap();
        calc_once(q, &doc)
            .into_iter()
            .map(|v| serde_json::to_value(v.as_ref()).unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(res, vec![json!({"n": 2}), json!({"n": 4})]);
    assert!(take_ro_function_error().is_none());
}

#[test]
fn user_function_receives_json_args() {
    let caller = setup_caller(|name, args| {
        assert_eq!(name, "has_tag");
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], json!(["a", "b", "c"]));
        assert_eq!(args[1], json!("b"));
        Ok(Some(Value::Bool(true)))
    });
    let doc = json!({"items": [{"tags": ["a", "b", "c"]}]});
    let res = with_ro_function_caller(caller, || {
        let q = compile(r#"$.items[?(has_tag(@.tags, "b") == true)]"#).unwrap();
        calc_once(q, &doc).len()
    });
    assert_eq!(res, 1);
}

#[test]
fn builtin_function_takes_priority_over_user_function() {
    // If a user registers `length`, the built-in must still win.
    let caller = setup_caller(|name, _args| {
        assert_ne!(name, "length", "built-in must not fall through to caller");
        Ok(Some(Value::Null))
    });
    let doc = json!({"items": [{"s": "abc"}, {"s": "ab"}]});
    let res = with_ro_function_caller(caller, || {
        let q = compile("$.items[?(length(@.s) == 3)]").unwrap();
        calc_once(q, &doc).len()
    });
    assert_eq!(res, 1);
}

#[test]
fn user_function_error_is_recorded() {
    let caller = setup_caller(|_name, _args| Err("boom from function".into()));
    let doc = json!({"items": [{"x": 1}]});
    let _ = with_ro_function_caller(caller, || {
        let q = compile("$.items[?(bad(@.x) == 1)]").unwrap();
        calc_once(q, &doc)
    });
    let err = take_ro_function_error().expect("error should be recorded");
    assert!(err.contains("boom"), "err was: {err}");
}

#[test]
fn user_function_none_result_is_nothing() {
    let caller = setup_caller(|_name, _args| Ok(None));
    let doc = json!({"items": [{"x": 1}, {"x": 2}]});
    let res = with_ro_function_caller(caller, || {
        let q = compile("$.items[?(maybe(@.x) == 1)]").unwrap();
        calc_once(q, &doc)
    });
    assert!(res.is_empty());
    assert!(take_ro_function_error().is_none());
}

#[test]
fn user_function_in_projection() {
    let caller = setup_caller(|name, args| {
        assert_eq!(name, "double");
        Ok(Some(Value::from(args[0].as_i64().unwrap() * 2)))
    });
    let doc = json!({"n": 21});
    let res = with_ro_function_caller(caller, || {
        let q = compile("double($.n)").unwrap();
        assert!(q.is_projection());
        calc_once_projection(q, &doc)
    });
    assert_eq!(res, vec![json!(42)]);
}

#[test]
fn user_function_numeric_comparison() {
    let caller = setup_caller(|name, args| {
        assert_eq!(name, "score");
        // Return a number; compare in the filter.
        let age = args[0].as_i64().unwrap();
        Ok(Some(Value::from(age * 10)))
    });
    let doc = json!({"people": [{"age": 3}, {"age": 5}, {"age": 7}]});
    let res = with_ro_function_caller(caller, || {
        let q = compile("$.people[?(score(@.age) >= 50)]").unwrap();
        calc_once(q, &doc)
            .into_iter()
            .map(|v| serde_json::to_value(v.as_ref()).unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(res, vec![json!({"age": 5}), json!({"age": 7})]);
}
