//! 模块草稿原样保留 JSON。只有展开后的常量动作可进入普通作业解析器。
mod compile;
mod interop;
pub use interop::*;
mod geometry;
pub use compile::*;
pub use geometry::*;
use serde_json::{json, Value};

pub type ModuleResult<T> = Result<T, String>;

pub(crate) fn contains_relative(actions: &Value) -> bool {
    actions.as_array().is_some_and(|rows| {
        rows.iter().any(|a| {
            a.get("at").is_some()
                || a.get("target").is_some_and(Value::is_object)
                || ["location", "direction", "name", "frame"]
                    .iter()
                    .any(|k| a[k].get("param").is_some())
        })
    })
}

pub fn parse_module(text: &str) -> ModuleResult<Value> {
    let doc: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if doc["kind"] != "operation_module" || doc.get("frame_replicator").is_some() {
        return Err("请打开独立的 *.module.json，不能混用普通作业标记".into());
    }
    Ok(doc)
}

pub fn identifier(value: &Value) -> ModuleResult<&str> {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.chars().all(|c| c.is_alphanumeric() || "_-".contains(c))
        })
        .ok_or_else(|| format!("无效标识 {value}，请使用文字、数字、下划线或短横线"))
}

pub fn new_document(id: &str) -> Value {
    json!({"kind":"operation_module","schema_version":1,"id":id,"revision":1,"stage":{"mode":"any"},"title":"新模块","parameters":[],"actions":[]})
}

/// 引用用 id 而非标签。替换和删除都是单次草稿更改。
pub fn change_parameter(doc: &mut Value, old: &str, new: &str, remove: bool) -> ModuleResult<()> {
    let mut copy = doc.clone();
    let parameters = copy["parameters"].as_array_mut().ok_or("缺少参数表")?;
    let index = parameters
        .iter()
        .position(|p| p["id"] == old)
        .ok_or("找不到参数")?;
    if !remove {
        identifier(&json!(new))?;
        if parameters.iter().any(|p| p["id"] == new) {
            return Err("参数标识重复".into());
        }
        parameters[index]["id"] = json!(new);
    } else {
        let removed = parameters.remove(index);
        if !new.is_empty()
            && !parameters
                .iter()
                .any(|p| p["id"] == new && p["type"] == removed["type"])
        {
            return Err("请指定同类型的替代参数".into());
        }
    }
    fn replace(value: &mut Value, old: &str, new: &str) -> bool {
        match value {
            Value::Array(values) => values.iter_mut().all(|v| replace(v, old, new)),
            Value::Object(map) => {
                if map.get("param").is_some_and(|id| id == old) {
                    if new.is_empty() {
                        return false;
                    }
                    map.insert("param".into(), json!(new));
                }
                map.values_mut().all(|v| replace(v, old, new))
            }
            _ => true,
        }
    }
    let mut affected = Vec::new();
    if let Some(actions) = copy["actions"].as_array_mut() {
        for a in actions {
            if !replace(a, old, new) {
                affected.push(a["id"].to_string())
            }
        }
    }
    if !replace(&mut copy["parameters"], old, new) {
        affected.push("默认值".into())
    }
    if !affected.is_empty() {
        return Err(format!(
            "{} 正引用此参数，请填替代标识或取消",
            affected.join("、")
        ));
    }
    *doc = copy;
    Ok(())
}
