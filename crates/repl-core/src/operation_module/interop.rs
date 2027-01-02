use super::{identifier, new_document, Expansion, ModuleResult};
use crate::{ActionId, ActionType, JobDocument};
use serde_json::{json, Value};
use std::collections::HashSet;

/// 选区外部署只能作为建议，除非使用者明确把部署也选进来。
pub fn extract(
    job: &JobDocument,
    selected: &[ActionId],
    origin: Option<i64>,
    id: &str,
) -> ModuleResult<Value> {
    identifier(&json!(id))?;
    let selected: HashSet<_> = selected.iter().copied().collect();
    let drafts = job.actions();
    let first = drafts
        .iter()
        .find(|a| selected.contains(&a.id))
        .and_then(|a| a.frame)
        .ok_or("请选择带帧号的动作")?;
    let start = origin.unwrap_or(first);
    if start < 0 || start > first {
        return Err("零点必须在 0 与首个选中动作之间".into());
    }
    let mut doc = new_document(id);
    doc["title"] = json!(job.title());
    doc["details"] = json!(job.details());
    doc["stage"] = json!({"mode":"fixed","stage_id":job.stage_name()});
    let mut actions = Vec::new();
    let mut parameters = Vec::new();
    let mut deployed = Vec::new();
    let mut names = HashSet::new();
    for (index, a) in drafts.iter().enumerate() {
        let included = selected.contains(&a.id);
        let key = format!("a{}", a.id.get());
        let kind = ActionType::parse(&a.kind);
        let mut candidates = deployed
            .iter()
            .filter(|(_, name, p, _): &&(_, String, _, _)| {
                a.location
                    .map_or_else(|| name == &a.name, |loc| *p == Some(loc))
            });
        let one = candidates
            .next()
            .filter(|_| candidates.next().is_none())
            .cloned();
        if included {
            let frame = a.frame.ok_or_else(|| format!("第 {} 步缺帧", index + 1))?;
            let mut row = json!({"id":key,"at":frame.checked_sub(start).filter(|v|*v>=0).ok_or("选区早于零点")?,"type":kind.ok_or("未知作业动作")?.as_str()});
            let mut extra = job.root()["actions"][index]
                .as_object()
                .ok_or("动作必须是对象")?
                .clone();
            for k in ["frame", "type", "name", "location", "direction", "doc"] {
                extra.remove(k);
            }
            if !extra.is_empty() {
                row["extensions"] = Value::Object(extra);
            }
            if !a.doc.is_empty() {
                row["doc"] = json!(a.doc)
            }
            if !a.name.is_empty() {
                row["name"] = json!(a.name)
            }
            if let Some(p) = a.location {
                row["location"] = json!([p.x, p.y])
            }
            if kind == Some(ActionType::Deploy) {
                names.insert(a.name.clone());
                row["direction"] = json!(format!("{:?}", a.direction));
            } else if matches!(kind, Some(ActionType::UseSkill | ActionType::Retreat))
                && a.location.is_none()
            {
                if let Some((deployment, _, _, true)) = &one {
                    row["target"] = json!({"deployment":deployment});
                } else {
                    let param = format!("tile_{key}");
                    let mut p = json!({"id":param,"label":format!("{} 的位置",a.name),"type":"target","required":true});
                    if let Some((_, _, Some(point), _)) = &one {
                        p["suggestion"] = json!([point.x, point.y]);
                    }
                    row["target"] = json!({"param":param});
                    parameters.push(p);
                }
            }
            actions.push(row);
        }
        match kind {
            Some(ActionType::Deploy) => deployed.push((key, a.name.clone(), a.location, included)),
            Some(ActionType::Retreat) => deployed.retain(|(_, name, p, _)| {
                a.location
                    .map_or_else(|| name != &a.name, |loc| *p != Some(loc))
            }),
            _ => (),
        }
    }
    if let Some(opers) = job.root().get("opers").and_then(Value::as_array) {
        doc["opers"] = Value::Array(
            opers
                .iter()
                .filter(|op| op["name"].as_str().is_some_and(|n| names.contains(n)))
                .cloned()
                .collect(),
        );
    }
    doc["deferred_targets"] = json!(job
        .deferred_target_names()
        .into_iter()
        .filter(|name| names.contains(name))
        .collect::<Vec<_>>());
    doc["parameters"] = Value::Array(parameters);
    doc["actions"] = Value::Array(actions);
    Ok(doc)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertMode {
    Merge,
    Shift,
}
impl Expansion {
    pub fn insertion_point(&self) -> ModuleResult<i64> {
        self.rows
            .first()
            .and_then(|r| r.action["frame"].as_i64()?.checked_sub(r.offset))
            .ok_or_else(|| "空模块不能插入".into())
    }
}
