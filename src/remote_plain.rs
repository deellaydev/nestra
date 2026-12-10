// remote без DelyOS (сборка без --features delyos): других машин нет — пустые списки, команды туда — отказ.
// Те же сигнатуры, что у remote.rs, для общих модулей (tui, nav) и main (--on, имя@машина).
pub use crate::lsjson::{key_of, Item, MARKS};
use crate::util::NAME;
use std::path::PathBuf;

const NO: &str = "другие машины (--on, имя@машина) есть только в сборке DelyOS";

pub struct Out { pub code: i32, pub out: String, pub err: String }

pub fn hosts() -> Vec<(String, String)> { vec![] }
pub fn all() -> Vec<(String, Result<Vec<Item>, String>)> { vec![] }
pub fn items() -> Vec<Item> { vec![] }
pub fn split(_s: &str) -> Option<(&str, &str)> { None }
pub fn poll() {}
/// Кэша нет: путь только для слежения за mtime (nav), туда никто не пишет.
pub fn cache_dir() -> PathBuf { crate::util::state_dir().join("nest-remote") }
pub fn open(_host: &str, _name: &str) -> Result<(), String> { Err(NO.into()) }
pub fn run(_host: &str, _args: &[&str], _secs: u64) -> Out { Out { code: 2, out: String::new(), err: NO.into() } }
pub fn cli(_host: &str, _args: &[&str], _secs: u64) -> i32 { eprintln!("{NAME}: {NO}"); 2 }
