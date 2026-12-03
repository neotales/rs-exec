//! Go template (`neotales-gotmpl`) and Sprig helper (`neotales-sprig`) integration.

use std::collections::BTreeMap;
use std::path::Path;

use neotales_args::{ArgValue, parse as parse_args};
use neotales_gotmpl::{FuncMap, MissingValueBehavior, RenderOptions, Template, Value};
use neotales_sprig::{Context as SprigContext, Value as SprigValue, call_with, helper_names};

use crate::error::Error;

/// Builds the default template model containing `.env`, `.os`, `.cwd`, `.args`, and caller data.
pub(crate) fn build_model(
    env: &BTreeMap<String, String>,
    cwd: &Path,
    args: &[String],
    extra: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut model = BTreeMap::new();

    let env_map: BTreeMap<String, Value> = env
        .iter()
        .map(|(key, val)| (key.clone(), Value::String(val.clone())))
        .collect();
    model.insert("env".to_owned(), Value::Map(env_map));

    let mut os_map = BTreeMap::new();
    os_map.insert(
        "platform".to_owned(),
        Value::String(std::env::consts::OS.to_owned()),
    );
    os_map.insert(
        "arch".to_owned(),
        Value::String(std::env::consts::ARCH.to_owned()),
    );
    os_map.insert(
        "family".to_owned(),
        Value::String(std::env::consts::FAMILY.to_owned()),
    );
    os_map.insert(
        "exe_suffix".to_owned(),
        Value::String(std::env::consts::EXE_SUFFIX.to_owned()),
    );
    os_map.insert(
        "dll_suffix".to_owned(),
        Value::String(std::env::consts::DLL_SUFFIX.to_owned()),
    );
    os_map.insert(
        "path_sep".to_owned(),
        Value::String(std::path::MAIN_SEPARATOR_STR.to_owned()),
    );
    os_map.insert("is_windows".to_owned(), Value::Bool(cfg!(windows)));
    os_map.insert(
        "is_linux".to_owned(),
        Value::Bool(cfg!(target_os = "linux")),
    );
    os_map.insert(
        "is_macos".to_owned(),
        Value::Bool(cfg!(target_os = "macos")),
    );
    os_map.insert("is_unix".to_owned(), Value::Bool(cfg!(unix)));
    model.insert("os".to_owned(), Value::Map(os_map));

    model.insert(
        "cwd".to_owned(),
        Value::String(cwd.to_string_lossy().into_owned()),
    );
    model.insert(
        "args".to_owned(),
        Value::List(args.iter().cloned().map(Value::String).collect()),
    );

    let parsed_args = parse_args(args);
    let flags_map: BTreeMap<String, Value> = parsed_args
        .iter()
        .map(|(name, val)| (name.to_owned(), from_arg_value(val)))
        .collect();
    model.insert("flags".to_owned(), Value::Map(flags_map));
    model.insert(
        "positional".to_owned(),
        Value::List(
            parsed_args
                .positional()
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );

    for (key, value) in extra {
        model.insert(key.clone(), value.clone());
    }

    model
}

const MAX_VALUE_DEPTH: usize = 64;

/// Renders `source` with `neotales-gotmpl` and `neotales-sprig` when template delimiters exist.
pub(crate) fn render_template(
    source: &str,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    args: &[String],
    extra: &BTreeMap<String, Value>,
) -> Result<String, Error> {
    if !source.contains("{{") {
        return Ok(source.to_owned());
    }

    let parsed = Template::parse(source).map_err(|error| Error::Template(error.to_string()))?;

    let env_snapshot = env.clone();
    let mut funcs = FuncMap::new();
    let names = helper_names();
    funcs.register_names(&names, move |name, arguments| {
        let sprig_args: Vec<SprigValue> = arguments.iter().map(to_sprig).collect();
        let context = SprigContext::with_environment(&env_snapshot);
        call_with(name, &sprig_args, &context)
            .map(|value| from_sprig(&value))
            .map_err(|error| neotales_gotmpl::Error::Function {
                name: name.to_owned(),
                message: error.to_string(),
            })
    });

    register_go_builtins(&mut funcs);
    let template = parsed.with_funcs(funcs);

    let model = build_model(env, cwd, args, extra);
    let mut options = RenderOptions::new();
    options.missing_value = MissingValueBehavior::Null;

    template
        .render_typed_with_options(&model, options)
        .map_err(|error| Error::Template(error.to_string()))
}

fn register_go_builtins(funcs: &mut FuncMap) {
    let builtins = ["eq", "ne", "lt", "le", "gt", "ge", "and", "or", "not"];
    funcs.register_names(&builtins, |name, args| match name {
        "eq" => go_eq(args),
        "ne" => go_ne(args),
        "lt" => go_cmp(args, "lt", std::cmp::Ordering::is_lt),
        "le" => go_cmp(args, "le", std::cmp::Ordering::is_le),
        "gt" => go_cmp(args, "gt", std::cmp::Ordering::is_gt),
        "ge" => go_cmp(args, "ge", std::cmp::Ordering::is_ge),
        "and" => Ok(go_and(args)),
        "or" => Ok(go_or(args)),
        "not" => go_not(args),
        _ => unreachable!(),
    });
}

fn go_truthy(value: &Value) -> bool {
    !value.is_empty()
}

fn go_and(args: &[Value]) -> Value {
    let mut last = Value::Bool(false);
    for arg in args {
        if !go_truthy(arg) {
            return arg.clone();
        }
        last = arg.clone();
    }
    last
}

fn go_or(args: &[Value]) -> Value {
    let mut last = Value::Bool(false);
    for arg in args {
        if go_truthy(arg) {
            return arg.clone();
        }
        last = arg.clone();
    }
    last
}

fn go_not(args: &[Value]) -> Result<Value, neotales_gotmpl::Error> {
    if args.len() != 1 {
        return Err(neotales_gotmpl::Error::Function {
            name: "not".to_owned(),
            message: format!("wrong number of args for not: want 1 got {}", args.len()),
        });
    }
    Ok(Value::Bool(!go_truthy(&args[0])))
}

fn go_eq(args: &[Value]) -> Result<Value, neotales_gotmpl::Error> {
    if args.len() < 2 {
        return Err(neotales_gotmpl::Error::Function {
            name: "eq".to_owned(),
            message: format!(
                "wrong number of args for eq: want at least 2 got {}",
                args.len()
            ),
        });
    }
    let first = &args[0];
    Ok(Value::Bool(
        args[1..].iter().any(|other| values_equal(first, other)),
    ))
}

fn go_ne(args: &[Value]) -> Result<Value, neotales_gotmpl::Error> {
    if args.len() != 2 {
        return Err(neotales_gotmpl::Error::Function {
            name: "ne".to_owned(),
            message: format!("wrong number of args for ne: want 2 got {}", args.len()),
        });
    }
    Ok(Value::Bool(!values_equal(&args[0], &args[1])))
}

fn go_cmp(
    args: &[Value],
    name: &str,
    predicate: fn(std::cmp::Ordering) -> bool,
) -> Result<Value, neotales_gotmpl::Error> {
    if args.len() != 2 {
        return Err(neotales_gotmpl::Error::Function {
            name: name.to_owned(),
            message: format!("wrong number of args for {name}: want 2 got {}", args.len()),
        });
    }
    let ordering = match (&args[0], &args[1]) {
        (Value::Number(a) | Value::Float(a), Value::Number(b) | Value::Float(b)) => a
            .partial_cmp(b)
            .ok_or_else(|| neotales_gotmpl::Error::Function {
                name: name.to_owned(),
                message: "cannot compare NaN values".to_owned(),
            })?,
        (Value::String(a), Value::String(b)) => a.cmp(b),
        _ => {
            return Err(neotales_gotmpl::Error::Function {
                name: name.to_owned(),
                message: format!("incompatible types for {name}"),
            });
        }
    };
    Ok(Value::Bool(predicate(ordering)))
}

fn values_equal(left: &Value, right: &Value) -> bool {
    values_equal_depth(left, right, 0)
}

fn values_equal_depth(left: &Value, right: &Value, depth: usize) -> bool {
    if depth >= MAX_VALUE_DEPTH {
        return false;
    }
    match (left, right) {
        (Value::Number(a) | Value::Float(a), Value::Number(b) | Value::Float(b)) => {
            a.partial_cmp(b) == Some(std::cmp::Ordering::Equal)
        }
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Null, Value::Null) => true,
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| values_equal_depth(x, y, depth + 1))
        }
        (Value::Map(a), Value::Map(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((ka, va), (kb, vb))| ka == kb && values_equal_depth(va, vb, depth + 1))
        }
        (
            Value::Object {
                display: da,
                members: ma,
            },
            Value::Object {
                display: db,
                members: mb,
            },
        ) => {
            da == db
                && ma.len() == mb.len()
                && ma
                    .iter()
                    .zip(mb)
                    .all(|((ka, va), (kb, vb))| ka == kb && values_equal_depth(va, vb, depth + 1))
        }
        _ => false,
    }
}

fn from_arg_value(value: &ArgValue) -> Value {
    from_arg_value_depth(value, 0)
}

fn from_arg_value_depth(value: &ArgValue, depth: usize) -> Value {
    if depth >= MAX_VALUE_DEPTH {
        return Value::Null;
    }
    match value {
        ArgValue::Bool(flag) => Value::Bool(*flag),
        ArgValue::Number(num) => Value::Number(*num),
        ArgValue::String(text) => Value::String(text.clone()),
        ArgValue::Array(items) => Value::List(
            items
                .iter()
                .map(|item| from_arg_value_depth(item, depth + 1))
                .collect(),
        ),
    }
}

fn to_sprig(value: &Value) -> SprigValue {
    to_sprig_depth(value, 0)
}

fn to_sprig_depth(value: &Value, depth: usize) -> SprigValue {
    if depth >= MAX_VALUE_DEPTH {
        return SprigValue::Null;
    }
    match value {
        Value::String(s) => SprigValue::String(s.clone()),
        Value::Bool(b) => SprigValue::Bool(*b),
        Value::Number(n) => SprigValue::Number(*n),
        Value::Float(f) => SprigValue::Float(*f),
        Value::Null => SprigValue::Null,
        Value::List(items) => SprigValue::List(
            items
                .iter()
                .map(|item| to_sprig_depth(item, depth + 1))
                .collect(),
        ),
        Value::Map(entries) => SprigValue::Map(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), to_sprig_depth(v, depth + 1)))
                .collect(),
        ),
        Value::Object { display, members } => SprigValue::Object {
            display: display.clone(),
            members: members
                .iter()
                .map(|(k, v)| (k.clone(), to_sprig_depth(v, depth + 1)))
                .collect(),
        },
        Value::Method { helper, receiver } => SprigValue::Method {
            helper: helper.clone(),
            receiver: Box::new(to_sprig_depth(receiver, depth + 1)),
        },
    }
}

fn from_sprig(value: &SprigValue) -> Value {
    from_sprig_depth(value, 0)
}

fn from_sprig_depth(value: &SprigValue, depth: usize) -> Value {
    if depth >= MAX_VALUE_DEPTH {
        return Value::Null;
    }
    match value {
        SprigValue::String(s) => Value::String(s.clone()),
        SprigValue::Bool(b) => Value::Bool(*b),
        SprigValue::Number(n) => Value::Number(*n),
        SprigValue::Float(f) => Value::Float(*f),
        SprigValue::Null => Value::Null,
        SprigValue::List(items) => Value::List(
            items
                .iter()
                .map(|item| from_sprig_depth(item, depth + 1))
                .collect(),
        ),
        SprigValue::Map(entries) => Value::Map(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), from_sprig_depth(v, depth + 1)))
                .collect(),
        ),
        SprigValue::Object { display, members } => Value::Object {
            display: display.clone(),
            members: members
                .iter()
                .map(|(k, v)| (k.clone(), from_sprig_depth(v, depth + 1)))
                .collect(),
        },
        SprigValue::Method { helper, receiver } => Value::Method {
            helper: helper.clone(),
            receiver: Box::new(from_sprig_depth(receiver, depth + 1)),
        },
    }
}
