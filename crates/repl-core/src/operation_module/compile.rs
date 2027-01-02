use super::{identifier, pair, tile, Formation, ModuleResult};
use crate::{level::Buildable, tile::is_on_screen, Copilot, Level, Point, TileProjection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct Invocation<'a> {
    pub stage: &'a str,
    pub start: i64,
    pub values: Value,
    pub preset: Value,
    pub cursor: Option<Point>,
    pub known: Vec<(String, Point)>,
    pub level: Option<&'a Level>,
    pub dependencies: Vec<Value>,
}
impl<'a> Invocation<'a> {
    pub fn new(stage: &'a str, start: i64) -> Self {
        Self {
            stage,
            start,
            values: json!({}),
            preset: json!({}),
            cursor: None,
            known: vec![],
            level: None,
            dependencies: vec![],
        }
    }
}
#[derive(Debug, Clone)]
pub struct ExpandedRow {
    pub path: String,
    pub offset: i64,
    pub order: usize,
    pub source: String,
    pub action: Value,
}
#[derive(Debug, Clone)]
pub struct Expansion {
    pub rows: Vec<ExpandedRow>,
    pub duration: i64,
    pub absolute: Value,
}
impl Expansion {
    pub fn job(&self) -> ModuleResult<Copilot> {
        if self.rows.iter().all(|row| row.action["type"] == "Output") {
            return Err("空模块或纯注释只能预览".into());
        }
        Copilot::parse(&self.absolute.to_string()).map_err(|e| e.to_string())
    }
}
fn frames(value: &Value) -> ModuleResult<i64> {
    value
        .as_i64()
        .filter(|n| *n >= 0)
        .ok_or_else(|| format!("需要非负整数帧，收到 {value}"))
}
fn add(a: i64, b: i64) -> ModuleResult<i64> {
    a.checked_add(b).ok_or_else(|| "帧数相加溢出".into())
}
fn nonempty(value: &Value) -> ModuleResult<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "需要非空名称".into())
}
fn array<'a>(obj: &'a Value, key: &str) -> ModuleResult<&'a [Value]> {
    match obj.get(key) {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| format!("{key} 应为数组")),
    }
}
fn point_value(p: Point) -> Value {
    json!([p.x, p.y])
}

#[derive(Default)]
struct Parameters {
    values: BTreeMap<String, (String, Value, String)>,
}
impl Parameters {
    fn resolve(&self, key: &str, kind: &str) -> ModuleResult<Value> {
        let (actual, value, _) = self
            .values
            .get(key)
            .ok_or_else(|| format!("参数 {key} 缺失或引用成环"))?;
        if kind != actual && !(kind == "target" && actual == "tile") {
            return Err(format!("参数 {key} 需要 {kind}，实际为 {actual}"));
        }
        Ok(value.clone())
    }
    fn field(&self, value: &Value, kind: &str) -> ModuleResult<Value> {
        if let Some(key) = value.get("param") {
            if value.as_object().unwrap().len() != 1 {
                return Err("参数不能混用其他值".into());
            }
            self.resolve(identifier(key)?, kind)
        } else {
            Ok(value.clone())
        }
    }
    fn parse(
        doc: &Value,
        values: &Value,
        preset: &Value,
        cursor: Option<Point>,
    ) -> ModuleResult<Self> {
        let mut pending = BTreeMap::new();
        for p in array(doc, "parameters")? {
            let key = identifier(&p["id"])?;
            if pending.insert(key, p).is_some() {
                return Err(format!("重复参数 {key}"));
            }
        }
        if pending.len() > 256 {
            return Err("参数过多".into());
        }
        for supplied in [values, preset] {
            for key in supplied.as_object().ok_or("参数值必须是对象")?.keys() {
                if !pending.contains_key(key.as_str()) {
                    return Err(format!("未声明参数 {key}，不能覆盖固定字段"));
                }
            }
        }
        let mut result = Parameters::default();
        while !pending.is_empty() {
            let count = pending.len();
            for (key, p) in pending.clone() {
                let kind = nonempty(&p["type"])?;
                for flag in ["required", "each_time"] {
                    if p.get(flag).is_some_and(|v| !v.is_boolean()) {
                        return Err(format!("{key}.{flag} 需要布尔值"));
                    }
                }
                let (raw, origin) = if let Some(v) = values.get(key) {
                    (v, "本次")
                } else if p["each_time"] == true {
                    return Err(format!("{key} 必须本次填写"));
                } else if let Some(v) = preset.get(key) {
                    (v, "预设")
                } else {
                    (&p["default"], "默认")
                };
                if raw.is_null() {
                    return Err(format!("参数 {key} {} 待填写", p["label"]));
                }
                if let Some(reference) = raw.get("param") {
                    if pending.contains_key(identifier(reference)?) {
                        continue;
                    }
                }
                let mut value = result.field(raw, kind)?;
                if value.get("source").is_some() {
                    if !matches!(kind, "tile" | "target")
                        || value["source"] != "cursor"
                        || value.as_object().unwrap().len() != 1
                    {
                        return Err(format!("参数 {key} 需手动选择或来源无效"));
                    }
                    value = point_value(
                        cursor.ok_or_else(|| format!("参数 {key} 未取到鼠标格，请手选"))?,
                    );
                }
                let validate = || -> ModuleResult<()> {
                    match kind {
                        "operator" => {
                            nonempty(&value)?;
                        }
                        "frames" => {
                            let n = frames(&value)?;
                            let min = p.get("min").map(frames).transpose()?.unwrap_or(0);
                            let max = p.get("max").map(frames).transpose()?.unwrap_or(i64::MAX);
                            if !(min..=max).contains(&n) {
                                return Err(format!("帧超出范围 {min}～{max}"));
                            }
                        }
                        "direction" => {
                            Formation::default().direction(nonempty(&value)?)?;
                        }
                        "target" if value.is_string() => {
                            nonempty(&value)?;
                        }
                        "target" if value.get("deployment").is_some() => {
                            identifier(&value["deployment"])?;
                        }
                        "target" | "tile" => {
                            tile(&value)?;
                        }
                        _ => return Err(format!("未知类型 {kind}")),
                    }
                    Ok(())
                };
                validate().map_err(|e| format!("参数 {key}: {e}"))?;
                result.values.insert(
                    key.into(),
                    (kind.into(), value, format!("{origin} {key}={raw}")),
                );
                pending.remove(key);
            }
            if pending.len() == count {
                return Err(format!("参数引用环 {:?}", pending.keys()));
            }
        }
        Ok(result)
    }
    fn time(&self, value: &Value, prior: &HashMap<String, i64>) -> ModuleResult<i64> {
        if let Some(obj) = value.as_object() {
            if obj.len() == 2 && obj.contains_key("after") && obj.contains_key("delta") {
                let id = identifier(&obj["after"])?;
                let base = *prior
                    .get(id)
                    .ok_or_else(|| format!("after 必须引用更早的动作 {id}"))?;
                return add(base, self.time(&obj["delta"], prior)?);
            }
            if obj.len() == 1 && obj.contains_key("sum") {
                let parts = array(value, "sum")?;
                if parts.is_empty() {
                    return Err("sum 缺少加数".into());
                }
                return parts
                    .iter()
                    .try_fold(0, |sum, part| add(sum, self.time(part, prior)?));
            }
        }
        frames(&self.field(value, "frames")?)
    }
    fn action(&self, a: &Value, scope: &str, frame: i64) -> ModuleResult<(Value, String)> {
        let kind = nonempty(&a["type"])?;
        if !matches!(kind, "Deploy" | "Skill" | "Retreat" | "Output") {
            return Err(format!("不支持的动作 {kind}"));
        }
        if kind != "Deploy" && a.get("direction").is_some() {
            return Err("仅部署允许 direction".into());
        }
        if kind == "Output"
            && ["name", "location", "target"]
                .iter()
                .any(|key| a.get(key).is_some())
        {
            return Err("注释不接受目标或位置".into());
        }
        let mut action = json!({"type":kind,"frame":frame});
        for key in ["doc", "extensions"] {
            if let Some(v) = a.get(key) {
                action[key] = v.clone()
            }
        }
        if kind == "Output" {
            return Ok((action, "注释".into()));
        }
        if let Some(name) = a.get("name") {
            action["name"] = json!(nonempty(&self.field(name, "operator")?)?)
        }
        if a.get("target").is_some() && (a.get("location").is_some() || kind == "Deploy") {
            return Err("target 与部署或 location 冲突".into());
        }
        let mut formation = Formation::default();
        let mut source = "按名称".to_string();
        if let Some(loc) = a.get("location") {
            let value = self.field(loc, "tile")?;
            let location = if let Some(anchor) = value.get("anchor") {
                if value
                    .as_object()
                    .unwrap()
                    .keys()
                    .any(|k| !matches!(k.as_str(), "anchor" | "mirror" | "rotation" | "offset"))
                {
                    return Err("阵型坐标包含未知字段".into());
                }
                formation.mirror = value
                    .get("mirror")
                    .map(|v| v.as_bool().ok_or("mirror 需要布尔值"))
                    .transpose()?
                    .unwrap_or(false);
                let rotation = self.field(&value["rotation"], "frames")?;
                if !rotation.is_null() {
                    formation.rotation =
                        u16::try_from(frames(&rotation)?).map_err(|_| "rotation 越界")?;
                }
                formation.position(tile(&self.field(anchor, "tile")?)?, pair(&value["offset"])?)?
            } else {
                tile(&value)?
            };
            action["location"] = point_value(location);
            source = format!("格子 {loc}");
        }
        if let Some(target) = a.get("target") {
            let value = self.field(target, "target")?;
            source = format!("目标 {target}");
            if let Some(id) = value.get("deployment") {
                if value.as_object().unwrap().len() != 1 {
                    return Err("部署引用不唯一".into());
                }
                action["instance"] = json!(format!("{scope}/{}", identifier(id)?));
            } else if value.is_string() {
                if !action["name"].is_null() && action["name"] != value {
                    return Err("名称与引用目标不一致".into());
                }
                action["name"] = json!(nonempty(&value)?)
            } else {
                action["location"] = point_value(tile(&value)?)
            }
        }
        if kind == "Deploy" {
            nonempty(&action["name"])?;
            let direction = self.field(&a["direction"], "direction")?;
            action["direction"] =
                json!(formation.direction(nonempty(&direction).map_err(|_| "缺少 direction")?)?);
            tile(&action["location"])?;
        }
        Ok((action, source))
    }
}
struct Compiler<'a> {
    input: &'a Invocation<'a>,
    dependencies: HashMap<(String, u64), &'a Value>,
    stack: Vec<String>,
    rows: Vec<ExpandedRow>,
    visited: usize,
}
impl Compiler<'_> {
    fn collect(
        &mut self,
        doc: &Value,
        scope: &str,
        base: i64,
        values: &Value,
        preset: &Value,
    ) -> ModuleResult<()> {
        let id = identifier(&doc["id"])?;
        if self.stack.len() >= 8 || self.stack.iter().any(|p| p == id) {
            return Err(format!("{scope} 嵌套超过 8 层或循环引用 {id}"));
        }
        self.stack.push(id.into());
        if doc["kind"] != "operation_module"
            || doc["schema_version"] != 1
            || doc["revision"].as_u64().unwrap_or_default() == 0
            || doc.get("frame_replicator").is_some()
        {
            return Err(format!("{scope} 模块类型、版本或修订无效"));
        }
        match doc["stage"]["mode"].as_str() {
            Some("any") => (),
            Some("fixed") if doc["stage"]["stage_id"] == self.input.stage => (),
            _ => return Err(format!("{scope} 关卡不匹配 {}", self.input.stage)),
        }
        let parameters = Parameters::parse(doc, values, preset, self.input.cursor)
            .map_err(|e| format!("{scope} {e}"))?;
        let mut previous = 0;
        let mut prior = HashMap::new();
        for (index, action) in array(doc, "actions")?.iter().enumerate() {
            self.visited += 1;
            if self.visited > 8192 || self.rows.len() >= 4096 {
                return Err(format!("{scope} 超过 4096 条动作或调用上限"));
            }
            let key = identifier(&action["id"])
                .map_err(|e| format!("{scope} 第 {} 步 {e}", index + 1))?;
            let path = format!("{scope}/{key}");
            for key in [
                "repeat",
                "condition",
                "script",
                "loop",
                "wait",
                "delay",
                "pre_delay",
                "post_delay",
                "speed",
                "resume",
                "kills",
                "costs",
            ] {
                if action.get(key).is_some() {
                    return Err(format!("{path}.{key} 不支持的执行字段"));
                }
            }
            if action.get("frame").is_some() {
                return Err(format!("{path} 不能混用 frame 和 at"));
            }
            let at = parameters
                .time(&action["at"], &prior)
                .map_err(|e| format!("{path}.at {e}"))?;
            if at < previous || prior.insert(key.to_owned(), at).is_some() {
                return Err(format!("{path}.at 时间倒退或标识重复"));
            }
            previous = at;
            let offset = add(base, at).map_err(|e| format!("{path}.at {e}"))?;
            let frame = add(self.input.start, offset).map_err(|e| format!("{path}.frame {e}"))?;
            if action["type"] == "Call" {
                let child = identifier(&action["module_id"])?;
                let revision = action["revision"].as_u64().ok_or("子模块缺少修订号")?;
                let dependency = *self
                    .dependencies
                    .get(&(child.into(), revision))
                    .ok_or_else(|| format!("{path} 缺少 {child} 修订 {revision}"))?;
                let mut args = action.get("values").cloned().unwrap_or(json!({}));
                for parameter in array(dependency, "parameters")? {
                    let name = identifier(&parameter["id"])?;
                    if let Some(v) = args.get_mut(name) {
                        *v = parameters.field(v, nonempty(&parameter["type"])?)?;
                    }
                }
                self.collect(
                    dependency,
                    &format!("{path}/{child}@{revision}"),
                    offset,
                    &args,
                    &json!({}),
                )?;
            } else {
                let (resolved, mut source) = parameters
                    .action(action, scope, frame)
                    .map_err(|e| format!("第 {} 步 {path} {e}", index + 1))?;
                for (id, (_, _, origin)) in &parameters.values {
                    if references(action, id) {
                        source.push_str(&format!(" · {origin}"))
                    }
                }
                self.rows.push(ExpandedRow {
                    path,
                    offset,
                    order: 1,
                    source,
                    action: resolved,
                });
            }
        }
        self.stack.pop();
        Ok(())
    }
}
fn references(value: &Value, id: &str) -> bool {
    match value {
        Value::Object(m) => value["param"] == id || m.values().any(|v| references(v, id)),
        Value::Array(a) => a.iter().any(|v| references(v, id)),
        _ => false,
    }
}

/// 合并后才检查实例的生存期，保证同帧和跨子调用的撤退也能使引用失效。
fn resolve_instances(rows: &mut [ExpandedRow], input: &Invocation) -> ModuleResult<()> {
    let projection = input.level.map(|l| TileProjection::compute(l, (0., 0.)));
    let mut live = HashMap::new();
    for (i, (name, location)) in input.known.iter().enumerate() {
        live.insert(format!("#{i}"), (name.clone(), *location));
    }
    let mut previous = None;
    let mut order = 0;
    for (index, row) in rows.iter_mut().enumerate() {
        order = if previous == Some(row.offset) {
            order + 1
        } else {
            1
        };
        previous = Some(row.offset);
        row.order = order;
        let a = &mut row.action;
        if a["type"] == "Output" {
            continue;
        }
        let context = format!("第 {} 步 {} {}", index + 1, row.path, a["type"]);
        let name = a["name"].as_str().unwrap_or_default().to_string();
        let deploy = a["type"] == "Deploy";
        let location = if let Some(loc) = a.get("location") {
            tile(loc).map_err(|e| format!("{context} {e}"))?
        } else {
            let (key, (resolved, loc)) = if let Some(key) = a["instance"].as_str() {
                live.get_key_value(key)
                    .ok_or_else(|| format!("{context} 部署 {key} 不存在或已撤退"))?
            } else {
                let mut candidates = live
                    .iter()
                    .filter(|(_, (n, _))| !name.is_empty() && *n == name);
                let first = candidates
                    .next()
                    .ok_or_else(|| format!("{context} 缺少 {name} 的位置"))?;
                if candidates.next().is_some() {
                    return Err(format!("{context} {name} 不唯一，请指定实例或格子"));
                }
                first
            };
            if !name.is_empty() && name != *resolved {
                return Err(format!("{context} 名称与部署不匹配"));
            }
            row.source.push_str(&format!(" → {key}"));
            a.as_object_mut().unwrap().remove("instance");
            a["name"] = json!(resolved);
            a["location"] = point_value(*loc);
            *loc
        };
        if let (Some(level), Some(map)) = (input.level, &projection) {
            let cell = level
                .tile(location)
                .ok_or_else(|| format!("{context} {location} 超出地图"))?;
            if deploy && matches!(cell.buildable, Buildable::None | Buildable::Invalid) {
                return Err(format!("{context} {location} 不能部署"));
            }
            let position = if deploy {
                map.side_pos(location)
            } else {
                map.normal_pos(location)
            };
            if !position.is_some_and(is_on_screen) {
                return Err(format!("{context} {location} 投影超出画面"));
            }
        }
        if deploy {
            if live.values().any(|(_, p)| *p == location) {
                return Err(format!("{context} {location} 重复部署"));
            }
            live.insert(row.path.clone(), (name, location));
        } else if a["type"] == "Retreat" {
            live.retain(|_, (_, p)| *p != location);
        }
    }
    Ok(())
}

pub fn expand(doc: &Value, input: &Invocation) -> ModuleResult<Expansion> {
    if input.start < 0
        || input.stage.trim().is_empty()
        || input.level.is_some_and(|l| l.key.stage_id != input.stage)
    {
        return Err("需要非负起点和匹配的关卡 stageId".into());
    }
    let mut compiler = Compiler {
        input,
        dependencies: HashMap::new(),
        stack: vec![],
        rows: vec![],
        visited: 0,
    };
    for dep in array(doc, "dependencies")?
        .iter()
        .chain(&input.dependencies)
    {
        let key = (
            identifier(&dep["id"])?.to_owned(),
            dep["revision"].as_u64().ok_or("依赖修订号缺失")?,
        );
        if compiler
            .dependencies
            .insert(key, dep)
            .is_some_and(|previous| previous != dep)
        {
            return Err("存在相同标识、相同修订的不同依赖".into());
        }
    }
    compiler.collect(
        doc,
        identifier(&doc["id"])?,
        0,
        &input.values,
        &input.preset,
    )?;
    let mut rows = compiler.rows;
    rows.sort_by_key(|row| row.offset);
    resolve_instances(&mut rows, input)?;
    let duration = rows.last().map_or(0, |row| row.offset);
    let mut seen = HashSet::new();
    let opers: Vec<_> = array(doc, "opers")?
        .iter()
        .filter(|op| {
            rows.iter()
                .any(|r| r.action["type"] == "Deploy" && r.action["name"] == op["name"])
                && seen.insert(op["name"].clone())
        })
        .collect();
    let actions: Vec<_> = rows.iter().map(|row| row.action.clone()).collect();
    let deferred = array(doc, "deferred_targets")?;
    let absolute = json!({
        "stage_name":input.stage,
        "frame_replicator":{"version":1,"speed":"1x","after_last_action":"pause","deferred_targets":deferred},
        "doc":{"title":doc["title"]},
        "opers":opers,
        "actions":actions
    });
    if !rows.is_empty() {
        Copilot::parse(&absolute.to_string()).map_err(|e| e.to_string())?;
    }
    Ok(Expansion {
        rows,
        duration,
        absolute,
    })
}
