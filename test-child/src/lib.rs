//! A child for deployer's test.sh. Built with CHILD_MODE set, so each build is
//! different bytes: a mode starting with `exit` shuts itself down in init (a
//! bad build), any other stays up until it's stopped (a good one).

#![no_std]
extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use packr_guest::{export, import, pack_types, Value, ValueType};

packr_guest::setup_guest!();

pack_types! {
    imports {
        theater:simple/self {
            log: func(msg: string),
            shutdown: func(data: option<list<u8>>) -> result<_, string>,
        }
    }
    exports {
        theater:simple/actor.init: func(config: value) -> result<_, string>,
    }
}

#[import(module = "theater:simple/self", name = "log")]
fn log(msg: String);

#[import(module = "theater:simple/self", name = "shutdown")]
fn shutdown(data: Option<Vec<u8>>) -> Value;

const MODE: &str = match option_env!("CHILD_MODE") {
    Some(m) => m,
    None => "stay",
};

#[export(name = "theater:simple/actor.init")]
fn init(_config: Value) -> Value {
    log(format!("test-child {}: init", MODE));
    if MODE.starts_with("exit") {
        let _ = shutdown(None);
    }
    let unit = Value::Tuple(Vec::new());
    Value::Result { ok_type: unit.infer_type(), err_type: ValueType::String, value: Ok(Box::new(unit)) }
}
