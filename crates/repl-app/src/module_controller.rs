//! 只有 launch 交出运行权。编辑、预览、提取和插入使用同一份离线文档。
use super::*;
use crate::module_keys::{Listener, Signal, Trigger};
use anyhow::{anyhow, bail, ensure, Result};
use repl_app::{
    battle_context::{dpi, Battlefield, ModuleStart, Pause},
    config::atomic_write,
    module_library::{unique_id, Library},
};
use repl_capture::GameWindow;
use repl_core::{operation_module::*, ActionId, Level, Viewport};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, path::PathBuf};

pub(super) struct Services {
    pub editor: Rc<RefCell<EditorState>>,
    pub copilot: Rc<RefCell<Option<Copilot>>>,
    pub pack: Rc<RefCell<Option<LevelPack>>>,
    pub ruler: Arc<dyn FrameSource>,
    pub config: Rc<RefCell<Config>>,
    pub cancel: Arc<AtomicBool>,
    pub bridge: Arc<BindingBridge>,
    pub log: Rc<RefCell<String>>,
    pub pending_choices: Rc<RefCell<BindingChoices>>,
    pub binding_opers: Rc<RefCell<Vec<String>>>,
}
struct Battle {
    stage: String,
    window: GameWindow,
    epoch: repl_frames::source::Epoch,
    field: Arc<Mutex<Battlefield>>,
    keys: Option<Listener>,
}
struct Request {
    lock: ModuleStart,
    cursor: Option<Point>,
    origin: &'static str,
    quick: bool,
}
struct Controller {
    services: Services,
    library: Library,
    doc: Value,
    path: Option<PathBuf>,
    saved: Value,
    undo: Vec<Value>,
    redo: Vec<Value>,
    chosen: BTreeSet<ActionId>,
    level: Option<Level>,
    battle: Option<Battle>,
    request: Option<Request>,
    serial: u64,
    active: Option<u64>,
    stopping: bool,
    preset: String,
    overrides: HashMap<String, String>,
    pending_insert: Option<(Value, InsertMode, String)>,
}
fn text(value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    if let Some(p) = value["param"].as_str() {
        return format!("${p}");
    }
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}
fn input(raw: &str) -> Value {
    let raw = raw.trim();
    if let Some(id) = raw.strip_prefix('$') {
        json!({"param":id})
    } else {
        serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
    }
}
fn item(key: &str, label: String, detail: String, selected: bool) -> ModuleItem {
    ModuleItem {
        key: key.into(),
        label: label.into(),
        detail: detail.into(),
        selected,
        offset: 0,
    }
}
fn model<T: 'static + Clone>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}
fn frame(raw: &str) -> Result<i64> {
    let n = raw
        .trim()
        .parse::<i64>()
        .map_err(|_| anyhow!("请输入非负整数帧"))?;
    ensure!(n >= 0, "帧号不能为负数");
    Ok(n)
}
fn raw_rows(doc: &Value) -> impl Iterator<Item = &Value> {
    doc["actions"].as_array().into_iter().flatten()
}
fn activation(ui: &MainWindow) {
    if let Some(window) = UiWindowControl::from_ui(ui) {
        window.activate_once();
    }
}
fn err(message: String) -> anyhow::Error {
    anyhow!(message)
}
fn selected_index(doc: &Value, m: &Modules) -> Result<usize> {
    raw_rows(doc)
        .position(|a| a["id"] == m.get_action_id().as_str())
        .ok_or_else(|| anyhow!("请先选择动作"))
}

impl Controller {
    fn id(&self) -> &str {
        self.doc["id"].as_str().unwrap_or("")
    }
    fn reset_inputs(&mut self, m: &Modules) {
        self.overrides.clear();
        if self.request.is_none() {
            m.set_calibration("".into());
            m.set_outline("".into());
        }
        m.set_picked("".into());
        m.set_cursor("".into());
        m.set_known("{}".into());
        m.set_cell("".into());
        self.pending_insert = None;
    }
    fn load(&mut self, m: &Modules, doc: Value, path: Option<PathBuf>) {
        self.saved = if path.is_some() {
            doc.clone()
        } else {
            Value::Null
        };
        self.path = path;
        self.doc = doc;
        self.undo.clear();
        self.redo.clear();
        self.preset.clear();
        m.set_preset("".into());
        self.reset_inputs(m);
        m.set_action_id("".into());
        m.set_advanced(!self.doc.is_null() && self.doc["schema_version"] != 1);
        if self.battle.is_none() && self.doc["stage"]["mode"] == "fixed" {
            m.set_stage(text(&self.doc["stage"]["stage_id"]).into());
            self.level = None;
        }
        m.set_tags(
            self.library
                .entries
                .get(self.id())
                .map_or_else(String::new, |entry| entry.tags.clone())
                .into(),
        );
        self.sync(m);
    }
    fn sync(&self, m: &Modules) {
        m.set_title(text(&self.doc["title"]).into());
        m.set_fixed(self.doc["stage"]["mode"] == "fixed");
        m.set_identity(
            format!(
                "{}   ·   {}  r{}",
                text(&self.doc["title"]),
                self.id(),
                self.doc["revision"]
            )
            .into(),
        );
        m.set_source(
            serde_json::to_string_pretty(&self.doc)
                .unwrap_or_default()
                .into(),
        );
        m.set_dirty(self.doc != self.saved);
        self.list(m);
        self.inputs(m);
        self.form(m);
        self.invalidate(m);
    }
    fn invalidate(&self, m: &Modules) {
        m.set_summary("待预览".into());
        let rows: Vec<_> = raw_rows(&self.doc)
            .map(|a| {
                let id = text(&a["id"]);
                let mut row = item(
                    &id,
                    format!(
                        "+{}   {}   {}",
                        text(&a["at"]),
                        text(&a["type"]),
                        text(&a["name"])
                    ),
                    format!(
                        "{id}   {} {} {}",
                        text(&a["location"]),
                        text(&a["target"]),
                        text(&a["doc"])
                    ),
                    m.get_action_id() == id,
                );
                row.offset = a["at"].as_i64().unwrap_or_default().clamp(0, 1000000) as i32;
                row
            })
            .collect();
        m.set_duration(rows.iter().map(|r| r.offset).max().unwrap_or_default());
        m.set_rows(model(rows));
    }
    fn list(&self, m: &Modules) {
        let needle = m.get_filter().to_lowercase();
        let mut entries = self
            .library
            .entries
            .iter()
            .filter(|(id, e)| {
                format!("{id} {} {} {}", e.tags, e.doc["title"], e.doc["stage"])
                    .to_lowercase()
                    .contains(&needle)
            })
            .collect::<Vec<_>>();
        entries.sort_by_key(|(_, entry)| std::cmp::Reverse((entry.favorite, entry.recent)));
        m.set_library(model(
            entries
                .into_iter()
                .map(|(id, e)| {
                    let stage = e.doc["stage"]["stage_id"].as_str().unwrap_or("通用");
                    let count = raw_rows(&e.doc).count();
                    let duration = raw_rows(&e.doc)
                        .last()
                        .and_then(|a| a["at"].as_i64())
                        .map_or_else(|| "待填写".to_owned(), |d| format!("{d} 帧"));
                    let deps = raw_rows(&e.doc).filter(|a| a["type"] == "Call").count();
                    item(
                        id,
                        format!(
                            "{}{}  r{} {}",
                            if e.favorite { "★ " } else { "" },
                            text(&e.doc["title"]),
                            e.doc["revision"],
                            e.tags
                        ),
                        format!("{stage} · {count} 步 · {duration} · {deps} 依赖"),
                        id == self.id(),
                    )
                })
                .collect(),
        ));
        let group = self.library.groups.get(m.get_stage().as_str());
        let key_label = |id: &str| {
            group
                .and_then(|g| g.iter().find(|(_, v)| v.as_str() == id))
                .map_or_else(String::new, |(k, _)| format!("F{k}"))
        };
        m.set_presets(model(
            self.library
                .presets
                .values()
                .filter(|p| p.module_id == self.id())
                .map(|p| {
                    let mismatch = if self.doc["revision"] != p.revision {
                        " · 需核对"
                    } else {
                        ""
                    };
                    item(
                        &p.preset_id,
                        format!(
                            "{}  {}  r{}{mismatch}",
                            p.title,
                            key_label(&p.preset_id),
                            p.revision
                        ),
                        p.values.to_string(),
                        self.preset == p.preset_id,
                    )
                })
                .collect(),
        ));
        m.set_feedback(
            format!(
                "本关停止键 {}  ·  快捷面板 {}",
                key_label("@stop"),
                key_label("@quick")
            )
            .into(),
        );
    }
    fn inputs(&self, m: &Modules) {
        let values = self
            .library
            .presets
            .get(&self.preset)
            .map_or(json!({}), |p| p.values.clone());
        let inputs = self.doc["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let id = text(&p["id"]);
                let kind = text(&p["type"]);
                let default = values.get(&id).or_else(|| p.get("default")).map_or_else(
                    || {
                        p.get("suggestion")
                            .map_or_else(|| "待填".to_owned(), |v| format!("建议 {v}"))
                    },
                    text,
                );
                let display = self.overrides.get(&id).cloned().unwrap_or_default();
                item(
                    &id,
                    format!("{}  ·  {id}  ·  {default}", text(&p["label"])),
                    display,
                    matches!(kind.as_str(), "tile" | "target"),
                )
            })
            .collect();
        m.set_inputs(model(inputs));
    }
    fn form(&self, m: &Modules) {
        let action = raw_rows(&self.doc)
            .find(|a| a["id"] == m.get_action_id().as_str())
            .unwrap_or(&Value::Null);
        m.set_at(
            action
                .get("at")
                .map_or_else(|| "0".into(), |v| text(v).into()),
        );
        m.set_operator(text(&action["name"]).into());
        m.set_position(text(&action["location"]).into());
        m.set_facing(
            action
                .get("direction")
                .map_or_else(|| "Right".into(), |v| text(v).into()),
        );
        m.set_target(
            text(
                action["target"]
                    .get("deployment")
                    .unwrap_or(&action["target"]),
            )
            .into(),
        );
        m.set_note(text(&action["doc"]).into());
    }
    fn edit(&mut self, m: &Modules, cmd: &str, arg: &str) -> Result<()> {
        ensure!(
            m.get_editing() && self.doc["schema_version"] == 1,
            "仅允许编辑第一版模块"
        );
        let mut doc = self.doc.clone();
        match cmd {
            "undo" | "redo" => {
                let (from, to) = if cmd == "undo" {
                    (&mut self.undo, &mut self.redo)
                } else {
                    (&mut self.redo, &mut self.undo)
                };
                if let Some(before) = from.pop() {
                    to.push(std::mem::replace(&mut self.doc, before));
                    self.sync(m)
                }
                return Ok(());
            }
            "apply" => {
                doc = parse_module(&m.get_source()).map_err(err)?;
                ensure!(
                    doc["id"] == self.doc["id"]
                        && doc["revision"] == self.doc["revision"]
                        && doc["schema_version"] == 1,
                    "请用复制创建新标识，保存时自动更新修订号"
                );
            }
            "metadata" => {
                doc["title"] = json!(m.get_title().as_str());
                doc["stage"] = if m.get_fixed() {
                    json!({"mode":"fixed","stage_id":m.get_stage().as_str()})
                } else {
                    json!({"mode":"any"})
                };
            }
            "rename" | "remove-param" => {
                change_parameter(
                    &mut doc,
                    &m.get_param_id(),
                    &m.get_replacement(),
                    cmd == "remove-param",
                )
                .map_err(err)?;
            }
            "convert" => {
                let index = selected_index(&doc, m)?;
                let id = m.get_param_id();
                identifier(&json!(id.as_str())).map_err(err)?;
                let key = m.get_field();
                let kind = match key.as_str() {
                    "name" => "operator",
                    "location" => "tile",
                    "at" => "frames",
                    "direction" => "direction",
                    "target" => "target",
                    _ => bail!("字段不能转为参数"),
                };
                let default = doc["actions"][index][key.as_str()].clone();
                ensure!(
                    !default.is_null() && default.get("param").is_none(),
                    "请先给动作填写固定值"
                );
                if doc.get("parameters").is_none() {
                    doc["parameters"] = json!([])
                }
                let list = doc["parameters"]
                    .as_array_mut()
                    .ok_or_else(|| anyhow!("参数声明无效"))?;
                if let Some(existing) = list.iter().find(|p| p["id"] == id.as_str()) {
                    ensure!(existing["type"] == kind, "参数类型不匹配")
                } else {
                    list.push(
                        json!({"id":id.as_str(),"label":id.as_str(),"type":kind,"default":default}),
                    )
                }
                doc["actions"][index][key.as_str()] = json!({"param":id.as_str()});
            }
            "add" | "update" => {
                let mut action = if cmd == "add" {
                    json!({"id":unique_id(),"type":arg})
                } else {
                    doc["actions"][selected_index(&doc, m)?].clone()
                };
                ensure!(
                    action.is_object() && action["type"] != "Call",
                    "请在 JSON 中编辑子调用"
                );
                let deploy = action["type"] == "Deploy";
                let comment = action["type"] == "Output";
                let obj = action.as_object_mut().unwrap();
                for key in ["location", "name", "direction", "target", "doc"] {
                    obj.remove(key);
                }
                obj.insert("at".into(), input(&m.get_at()));
                if !m.get_note().is_empty() {
                    obj.insert("doc".into(), json!(m.get_note().as_str()));
                }
                if !comment {
                    if !m.get_operator().is_empty() {
                        obj.insert("name".into(), input(&m.get_operator()));
                    }
                    if deploy {
                        obj.insert("direction".into(), input(&m.get_facing()));
                    }
                    if !deploy && !m.get_target().is_empty() {
                        let target = input(&m.get_target());
                        obj.insert(
                            "target".into(),
                            if target.is_string() {
                                json!({"deployment":target})
                            } else {
                                target
                            },
                        );
                    } else if !m.get_position().is_empty() {
                        obj.insert("location".into(), input(&m.get_position()));
                    }
                }
                let id = text(&action["id"]);
                if cmd == "add" {
                    doc["actions"]
                        .as_array_mut()
                        .ok_or_else(|| anyhow!("缺少动作数组"))?
                        .push(action)
                } else {
                    let index = selected_index(&doc, m)?;
                    doc["actions"][index] = action
                }
                m.set_action_id(id.into());
            }
            "delete" | "up" | "down" => {
                let index = selected_index(&doc, m)?;
                let actions = doc["actions"].as_array_mut().unwrap();
                match cmd {
                    "delete" => {
                        actions.remove(index);
                        m.set_action_id("".into())
                    }
                    "up" if index > 0 => actions.swap(index, index - 1),
                    "down" if index + 1 < actions.len() => actions.swap(index, index + 1),
                    _ => (),
                }
            }
            _ => bail!("未知编辑操作"),
        }
        if doc != self.doc {
            if matches!(cmd, "rename" | "remove-param" | "apply") {
                self.overrides.clear();
                self.preset.clear();
                m.set_preset("".into());
            }
            self.undo.push(std::mem::replace(&mut self.doc, doc));
            if self.undo.len() > 100 {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
        self.sync(m);
        Ok(())
    }
    fn map(&mut self, m: &Modules) -> Result<()> {
        let stage = m.get_stage();
        self.level = None;
        m.set_cells(model(vec![]));
        let pack = self.services.pack.borrow();
        let pack = pack
            .as_ref()
            .ok_or_else(|| anyhow!("先在作业编辑中选择 MAA 资源目录"))?;
        let matches = pack.find_all(stage.trim());
        ensure!(
            matches.len() == 1 && matches[0].key.stage_id == stage.as_str(),
            "请填写唯一、完整的 stageId"
        );
        let level = pack.load_level(&stage)?;
        ensure!(
            level.key.stage_id == stage.as_str(),
            "地图与索引的 stageId 不一致"
        );
        self.level = Some(level);
        self.draw(m);
        self.list(m);
        Ok(())
    }
    fn draw(&self, m: &Modules) {
        if let Some(level) = &self.level {
            m.set_map_width(level.width());
            m.set_map_height(level.height());
            m.set_cells(model(
                level
                    .locations()
                    .map(|p| ModuleCell {
                        xx: p.x,
                        yy: p.y,
                        terrain: level.tile(p).unwrap().buildable as i32,
                        marked: m.get_cell() == format!("[{},{}]", p.x, p.y),
                    })
                    .collect(),
            ));
        } else {
            m.set_cells(model(vec![]));
        }
    }
    fn parameters(&self) -> Value {
        Value::Object(
            self.overrides
                .iter()
                .filter(|(_, v)| !v.trim().is_empty())
                .map(|(k, v)| (k.clone(), input(v)))
                .collect(),
        )
    }
    fn preview(&self, m: &Modules, start: i64, insert: bool) -> Result<Expansion> {
        let stage = m.get_stage();
        let mut invocation = Invocation::new(&stage, start);
        invocation.level = self.level.as_ref();
        invocation.values = self.parameters();
        if !self.preset.is_empty() {
            invocation.preset = self.library.active(&self.preset)?.values.clone()
        }
        if !insert {
            if m.get_editing() {
                if !m.get_cursor().trim().is_empty() {
                    invocation.cursor = Some(tile(&input(&m.get_cursor())).map_err(err)?)
                }
                let known: HashMap<String, Value> = serde_json::from_str(&m.get_known())?;
                for (name, v) in known {
                    invocation.known.push((name, tile(&v).map_err(err)?));
                }
            } else if let Some(battle) = &self.battle {
                invocation.known = battle.field.lock().unwrap().known();
                invocation.cursor = self.request.as_ref().and_then(|r| r.cursor);
            }
        }
        let bundle = self.library.bundle(&self.doc)?;
        let result = expand(&bundle, &invocation).map_err(err)?;
        let rows = result
            .rows
            .iter()
            .map(|r| {
                let a = &r.action;
                let mut row = item(
                    &r.path,
                    format!(
                        "+{}   →   F{}   ·   #{}   {}  {}  {} {}",
                        r.offset,
                        a["frame"],
                        r.order,
                        text(&a["type"]),
                        text(&a["name"]),
                        text(&a["location"]),
                        text(&a["direction"])
                    ),
                    format!("{}  ·  {}  {}", r.path, r.source, text(&a["doc"])),
                    false,
                );
                row.offset = r.offset.min(1000000) as i32;
                row
            })
            .collect();
        m.set_rows(model(rows));
        m.set_summary(
            format!(
                "{} 步 · +{} · 结束 F{}",
                result.rows.len(),
                result.duration,
                start + result.duration
            )
            .into(),
        );
        m.set_duration(result.duration.min(1000000) as i32);
        Ok(result)
    }
    fn records(&self, m: &Modules) {
        let mut rows = vec![];
        if let Some(battle) = &self.battle {
            for e in &battle.field.lock().unwrap().entries {
                rows.push(item(
                    &json!([e.location.x, e.location.y]).to_string(),
                    format!(
                        "{}  {}  {}",
                        e.name,
                        e.location,
                        if e.confirmed {
                            "已确认"
                        } else {
                            "待核对"
                        }
                    ),
                    format!("{}  ·  F{}", e.source, e.frame),
                    false,
                ));
            }
        }
        m.set_records(model(rows));
    }
    fn clear_request(&mut self, m: &Modules) {
        self.request = None;
        m.set_locked(false);
        m.set_locked_label("".into());
        if let Some(keys) = self.battle.as_ref().and_then(|b| b.keys.as_ref()) {
            keys.busy.store(false, Ordering::Release)
        }
    }
    fn disarm(&mut self, m: &Modules) {
        self.battle = None;
        self.clear_request(m);
        m.set_armed(false);
        self.reset_inputs(m);
        self.records(m);
        self.inputs(m);
        self.invalidate(m);
        m.set_calibration("".into());
        self.stopping = false;
    }
    fn arm(&mut self, m: &Modules) -> Result<()> {
        ensure!(!m.get_editing() && m.get_visible(), "只能从模块调用页启用");
        ensure!(!m.get_dirty(), "请先保存或放弃未保存的模块草稿");
        self.map(m)?;
        let pause = Pause::capture(&*self.services.ruler)?;
        let window = GameWindow::find()?;
        window.geometry()?;
        let stage = m.get_stage().to_string();
        let group = self.library.groups.get(&stage).cloned().unwrap_or_default();
        for id in group.values().filter(|p| !p.starts_with('@')) {
            self.library.active(id)?;
        }
        let keys = if group.is_empty() {
            None
        } else {
            Some(Listener::start(window, self.services.ruler.clone(), group)?)
        };
        self.battle = Some(Battle {
            stage,
            window,
            epoch: pause.epoch,
            keys,
            field: Arc::new(Mutex::new(Battlefield {
                pause: pause.epoch.pause,
                ..Default::default()
            })),
        });
        m.set_armed(true);
        m.set_notice(
            format!(
                "本局已启用 · F{}。确认游戏关卡与所选地图一致，停在一倍速暂停帧后调用。",
                pause.frame
            )
            .into(),
        );
        Ok(())
    }
    fn freeze(&mut self, m: &Modules, event: Option<&Trigger>) -> Result<()> {
        let battle = self
            .battle
            .as_ref()
            .ok_or_else(|| anyhow!("请先启用本局"))?;
        ensure!(
            battle.stage == m.get_stage().as_str()
                && self.active.is_none()
                && self.request.is_none(),
            "本局关卡变化或已有调用"
        );
        let ruler = &*self.services.ruler;
        let pause = if let Some(trigger) = event {
            trigger.pause
        } else {
            Pause::capture(ruler)?
        };
        pause.check(ruler)?;
        ensure!(
            pause.epoch.connection == battle.epoch.connection
                && pause.epoch.battle == battle.epoch.battle,
            "本局已失效"
        );
        let window = battle.window;
        ensure!(GameWindow::find()? == window, "游戏窗口已更换");
        let geometry = window.geometry()?;
        let scaling = dpi(window);
        let mut cursor = None;
        m.set_calibration("".into());
        m.set_outline("".into());
        if let Some(trigger) = event {
            ensure!(
                trigger.geometry == geometry && trigger.dpi == scaling && window.is_foreground(),
                "取格后窗口或焦点变化"
            );
            if let Some(point) = trigger.point {
                let viewport = Viewport::new(
                    geometry.width,
                    geometry.height,
                    self.services
                        .config
                        .borrow()
                        .ui_scaler_override
                        .unwrap_or(1.),
                );
                match hit_test(
                    self.level.as_ref().ok_or_else(|| anyhow!("地图未就绪"))?,
                    &viewport,
                    point,
                ) {
                    Ok(hit) => {
                        cursor = Some(hit.location);
                        m.set_cell(json!([hit.location.x, hit.location.y]).to_string().into());
                        self.draw(m);
                        let [a, b, c, d] = hit.outline;
                        m.set_outline(
                            format!(
                                "M {} {} L {} {} L {} {} L {} {} Z",
                                a.x, a.y, b.x, b.y, c.x, c.y, d.x, d.y
                            )
                            .into(),
                        );
                        m.set_calibration(
                            format!(
                                "候选 {} · 参考画面轮廓 {}",
                                hit.location,
                                hit.outline.map(|p| p.to_string()).join(" ")
                            )
                            .into(),
                        );
                    }
                    Err(error) => m.set_calibration(error.into()),
                }
            }
        }
        if let Some(keys) = &battle.keys {
            if event.is_none() {
                ensure!(
                    !keys.busy.swap(true, Ordering::AcqRel),
                    "已收到快捷请求，请勿重复触发"
                );
            }
        }
        self.serial += 1;
        let quick = event.is_some_and(|t| t.preset == "@quick");
        let origin = if quick {
            "快捷面板"
        } else if event.is_some() {
            "预设键"
        } else {
            "面板"
        };
        let lock = ModuleStart {
            id: self.serial,
            pause,
            window,
            geometry,
            dpi: scaling,
            field: battle.field.clone(),
        };
        {
            let mut field = battle.field.lock().unwrap();
            if field.pause != pause.epoch.pause {
                field.invalidate();
                field.pause = pause.epoch.pause;
            }
        }
        self.request = Some(Request {
            lock,
            cursor,
            origin,
            quick,
        });
        m.set_start(pause.frame.to_string().into());
        m.set_locked(true);
        m.set_locked_label(format!("#{0}  已锁定 F{1}", self.serial, pause.frame).into());
        log::info!(
            "模块 #{} {} 触发 F{} 样本 {}",
            self.serial,
            origin,
            pause.frame,
            pause.sample
        );
        Ok(())
    }
    fn launch(&mut self, ui: &MainWindow) -> Result<()> {
        let m = ui.global::<Modules>();
        ensure!(
            !m.get_editing()
                && m.get_visible()
                && !ui.get_running()
                && !ui.get_formation_scanning(),
            "当前模式不可执行"
        );
        let request = self.request.as_ref().ok_or_else(|| anyhow!("请求已取消"))?;
        let mut start = request.lock.clone();
        let ruler = &*self.services.ruler;
        let current = start.pause.check(ruler)?;
        ensure!(start.valid(ruler), "窗口、几何或连接已改变");
        if request.quick {
            start.pause = current;
        }
        ensure!(
            self.doc == self.saved && *self.library.current(self.id())? == self.doc,
            "请先保存并核对模块修订"
        );
        ensure!(self.level.is_some(), "地图缺失");
        self.invalidate(&m);
        let expansion = self.preview(&m, start.pause.frame, false)?;
        let job = expansion.job().map_err(err)?;
        let stage = self
            .battle
            .as_ref()
            .ok_or_else(|| anyhow!("本局失效"))?
            .stage
            .clone();
        ensure!(job.stage_name == stage, "关卡已改变");
        let id = self.id().to_string();
        start.pause.check(ruler)?;
        ensure!(start.valid(ruler), "展开期间窗口或本局发生变化");
        log::info!(
            "模块 #{} {} {} r{} 关卡 {} 起点 F{} 样本 {}",
            start.id,
            request.origin,
            id,
            self.doc["revision"],
            stage,
            start.pause.frame,
            start.pause.sample
        );
        for row in &expansion.rows {
            log::info!(
                "模块 #{} {} +{} F{} 同帧 {} {} {}",
                start.id,
                row.path,
                row.offset,
                row.action["frame"],
                row.order,
                row.source,
                row.action["type"]
            );
        }
        self.active = Some(start.id);
        self.request = None;
        m.set_locked(false);
        m.set_result("".into());
        self.services.bridge.reset();
        launch_run(
            ui,
            ui.as_weak(),
            job,
            self.services.config.borrow().clone(),
            RunMode::Module(start),
            None,
            self.services.ruler.clone(),
            self.services.cancel.clone(),
            self.services.bridge.clone(),
            self.services.log.clone(),
            self.services.pending_choices.clone(),
            self.services.binding_opers.clone(),
        );
        if let Err(e) = self.library.update(|copy| {
            if let Some(e) = copy.entries.get_mut(&id) {
                e.recent = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
            }
        }) {
            log::warn!("最近使用保存失败 {e}")
        }
        self.list(&m);
        Ok(())
    }
    fn use_preset(&mut self, m: &Modules, id: &str) -> Result<()> {
        let preset = self
            .library
            .presets
            .get(id)
            .ok_or_else(|| anyhow!("预设已删除"))?
            .clone();
        let doc = self.library.current(&preset.module_id)?.clone();
        let path = self.library.entries[&preset.module_id].path.clone();
        self.load(m, doc, Some(path));
        self.preset = id.into();
        m.set_preset(preset.title.into());
        self.list(m);
        self.inputs(m);
        if self.doc["revision"] != preset.revision {
            let previous =
                self.library.history.iter().find(|doc| {
                    doc["id"] == preset.module_id && doc["revision"] == preset.revision
                });
            let changed = ["stage", "parameters", "actions", "dependencies"]
                .into_iter()
                .filter(|key| previous.is_none_or(|old| old[key] != self.doc[key]))
                .collect::<Vec<_>>();
            bail!(
                "预设 r{} → r{}，变动字段 {}。请核对新值，重新保存预设并绑定快捷键。",
                preset.revision,
                self.doc["revision"],
                changed.join("、")
            );
        }
        self.library.active(id)?;
        Ok(())
    }
    fn tick(&mut self, ui: &MainWindow) -> Result<()> {
        let m = ui.global::<Modules>();
        if self.active.is_some() && !ui.get_running() {
            self.active = None;
            self.clear_request(&m);
            self.reset_inputs(&m);
            self.inputs(&m);
            self.invalidate(&m);
            self.records(&m);
            m.set_notice(ui.get_status_line());
            if self.stopping {
                self.disarm(&m);
                return Ok(());
            }
        }
        let Some(battle) = &self.battle else {
            return Ok(());
        };
        let epoch = self.services.ruler.epoch();
        if !self.services.ruler.status().is_connected()
            || epoch.battle != battle.epoch.battle
            || epoch.connection != battle.epoch.connection
            || battle.window.geometry().is_err()
            || !m.get_visible()
            || m.get_editing()
        {
            if ui.get_running() {
                self.services.cancel.store(true, Ordering::Release);
                self.stopping = true;
            } else {
                self.disarm(&m);
            }
            bail!("连接、窗口或战斗状态变化，本局已停用")
        }
        if !ui.get_running() {
            let changed = {
                let mut field = battle.field.lock().unwrap();
                if field.pause != epoch.pause {
                    field.invalidate();
                    field.pause = epoch.pause;
                    true
                } else {
                    false
                }
            };
            if changed {
                self.records(&m);
                self.invalidate(&m);
            }
        }
        if let Some(request) = &self.request {
            if !request.lock.valid(&*self.services.ruler)
                || request.lock.pause.check(&*self.services.ruler).is_err()
            {
                self.clear_request(&m);
                self.reset_inputs(&m);
                self.inputs(&m);
                self.invalidate(&m);
                bail!("起点、窗口或连接已变化，已取消请求。请重新触发")
            }
        }
        let signal = battle.keys.as_ref().and_then(|k| k.signals.try_recv().ok());
        match signal {
            Some(Signal::Trigger(event)) if !ui.get_running() && self.request.is_none() => {
                let result = (|| -> Result<()> {
                    if event.preset != "@quick" {
                        self.use_preset(&m, &event.preset)?;
                    }
                    self.freeze(&m, Some(&event))?;
                    if event.preset == "@quick" {
                        activation(ui);
                        m.set_notice("选择预设，核对候选格后确认执行".into());
                        Ok(())
                    } else {
                        self.launch(ui)
                    }
                })();
                if let Err(error) = result {
                    if self.request.is_none() {
                        self.clear_request(&m);
                    } else {
                        activation(ui);
                    }
                    return Err(error);
                }
            }
            Some(Signal::Stop) => {
                if self.active.is_some() || self.request.is_some() {
                    self.stop(&m, false);
                }
            }
            Some(Signal::Error(error)) => {
                if self.request.is_none() && self.active.is_none() {
                    self.clear_request(&m)
                }
                bail!(error)
            }
            _ => (),
        }
        Ok(())
    }
    fn stop(&mut self, m: &Modules, disable: bool) {
        if self.active.is_some() {
            self.stopping |= disable;
            self.services.cancel.store(true, Ordering::Release);
        } else if disable {
            self.disarm(m)
        } else {
            self.clear_request(m);
            self.reset_inputs(m);
            self.inputs(m);
            self.invalidate(m);
        }
        m.set_notice(
            if disable {
                "已停止使用模块"
            } else {
                "已取消本次调用"
            }
            .into(),
        );
    }
    fn selection(&mut self, ui: &MainWindow, cmd: &str, arg: &str) -> Result<()> {
        let m = ui.global::<Modules>();
        let editor = self.services.editor.borrow();
        let actions = editor.document().actions();
        self.chosen.retain(|id| actions.iter().any(|a| a.id == *id));
        if cmd == "multi" {
            m.set_multi(!m.get_multi());
            if m.get_multi() {
                self.chosen.clear();
            }
        }
        if cmd == "toggle" {
            let id = arg.parse::<u64>()?;
            if let Some(row) = actions.iter().find(|a| a.id.get() == id) {
                if !self.chosen.remove(&row.id) {
                    self.chosen.insert(row.id);
                }
            }
        }
        if cmd == "box" {
            let (from, to) = arg.split_once(',').ok_or_else(|| anyhow!("区间无效"))?;
            let (from, to) = (frame(from)?, frame(to)?);
            self.chosen.extend(
                actions
                    .iter()
                    .filter(|a| {
                        a.frame
                            .is_some_and(|f| (from.min(to)..=from.max(to)).contains(&f))
                    })
                    .map(|a| a.id),
            );
        }
        let mut rows = ui.get_editor_actions().iter().collect::<Vec<_>>();
        for row in &mut rows {
            row.selected = self.chosen.iter().any(|id| id.get() == row.id as u64);
        }
        ui.set_editor_actions(model(rows));
        m.set_selection(format!("已选 {} 步", self.chosen.len()).into());
        Ok(())
    }
    fn extract(&mut self, m: &Modules) -> Result<()> {
        let doc = {
            let editor = self.services.editor.borrow();
            let job = editor.document();
            let range = m.get_range();
            let mut selected = self.chosen.iter().copied().collect::<Vec<_>>();
            if !range.trim().is_empty() {
                let (first, last) = range
                    .split_once('-')
                    .ok_or_else(|| anyhow!("请输入起止帧，例如 150-249"))?;
                let range = frame(first)?..=frame(last)?;
                selected = job
                    .actions()
                    .iter()
                    .filter(|a| a.frame.is_some_and(|f| range.contains(&f)))
                    .map(|a| a.id)
                    .collect();
            } else if selected.is_empty() {
                selected.extend(editor.selected());
            }
            let origin = if m.get_anchor().trim().is_empty() {
                None
            } else {
                Some(frame(&m.get_anchor())?)
            };
            extract(job, &selected, origin, &unique_id()).map_err(err)?
        };
        self.load(m, doc, None);
        m.set_notice("已提取为未保存草稿。建议位置需核对，原作业保持不变。".into());
        Ok(())
    }
    fn insert(&mut self, ui: &MainWindow, mode: InsertMode) -> Result<()> {
        let m = ui.global::<Modules>();
        ensure!(m.get_editing(), "请从模块编辑页插入");
        self.invalidate(&m);
        if self.services.pack.borrow().is_some() {
            self.map(&m)?;
        }
        let output = self.preview(&m, frame(&m.get_start())?, true)?;
        let mut editor = self.services.editor.borrow_mut();
        let original = editor.document().to_pretty_json()?;
        let mut candidate = editor.document().clone();
        candidate.insert_expansion(&output, mode).map_err(err)?;
        if self.pending_insert.as_ref() != Some(&(output.absolute.clone(), mode, original.clone()))
        {
            let collisions = candidate
                .actions()
                .windows(2)
                .filter(|p| p[0].frame == p[1].frame)
                .count();
            self.pending_insert = Some((output.absolute, mode, original));
            m.set_notice(format!("插入后共 {collisions} 对相邻同帧动作。再次点击同一插入按钮确认，返回作业后可调整顺序或一次撤销。").into());
            return Ok(());
        }
        editor.insert_module(&output, mode).map_err(err)?;
        self.pending_insert = None;
        refresh_editor(ui, &editor, &self.services.copilot);
        refresh_editor_map(ui, self.services.pack.borrow().as_ref(), &editor);
        m.set_notice("已插入普通作业。切回作业编辑可一次撤销。".into());
        Ok(())
    }
    fn command(&mut self, ui: &MainWindow, cmd: &str, arg: &str) -> Result<()> {
        let m = ui.global::<Modules>();
        if cmd == "stop" || (cmd == "arm" && self.battle.is_some()) {
            self.stop(&m, cmd == "arm");
            return Ok(());
        }
        ensure!(
            !ui.get_running() && self.active.is_none(),
            "请等待当前运行结束"
        );
        if cmd == "clear-selection" {
            self.chosen.clear();
            m.set_range("".into());
            m.set_anchor("".into());
            m.set_selection("".into());
            m.set_multi(false);
            self.pending_insert = None;
            return Ok(());
        }
        if matches!(cmd, "multi" | "toggle" | "box") {
            return self.selection(ui, cmd, arg);
        }
        if m.get_advanced()
            && m.get_editing()
            && matches!(
                cmd,
                "page" | "advanced" | "preview" | "ruler" | "merge" | "shift" | "export"
            )
            && m.get_dirty()
        {
            self.edit(&m, "apply", "")?;
        }
        if cmd == "leave" || cmd == "page" {
            if m.get_visible() && cmd == "page" && m.get_editing() == (arg == "edit") {
                return Ok(());
            }
            if !m.get_visible() && cmd == "leave" {
                return Ok(());
            }
            ensure!(
                !ui.get_formation_scanning()
                    && !ui.get_formation_visible()
                    && !ui.get_continue_visible(),
                "请先完成当前对话"
            );
            if m.get_editing() && arg != "edit" {
                self.reset_inputs(&m);
                self.inputs(&m);
            }
            if self.battle.is_some() {
                self.disarm(&m);
            }
            m.set_visible(cmd != "leave");
            m.set_editing(arg == "edit");
            if cmd != "leave" {
                ui.set_editor_mode(arg == "edit");
                if m.get_stage().is_empty() {
                    m.set_stage(self.services.editor.borrow().document().stage_name().into());
                }
                m.set_notice(
                    if self.doc != self.saved {
                        "保留了未保存草稿，保存后才可执行。"
                    } else if m.get_editing() {
                        "离线编辑。表单中用 $标识引用参数。"
                    } else {
                        "选择模块和确切关卡，暂停后启用本局。"
                    }
                    .into(),
                );
                self.list(&m);
                self.inputs(&m);
                self.invalidate(&m);
            }
            return Ok(());
        }
        ensure!(m.get_visible(), "请先打开操作模块");
        if self.request.is_some() {
            ensure!(
                matches!(
                    cmd,
                    "run"
                        | "value"
                        | "tile"
                        | "choose-tile"
                        | "record"
                        | "register"
                        | "unregister"
                        | "preview"
                        | "reset"
                        | "cursor"
                ) || (matches!(cmd, "preset" | "load")
                    && self.request.as_ref().is_some_and(|r| r.quick)),
                "起点已锁定，请先停止本次请求"
            );
        }
        if self.battle.is_some() {
            ensure!(
                !matches!(
                    cmd,
                    "save"
                        | "bind"
                        | "open"
                        | "remove"
                        | "new"
                        | "copy"
                        | "extract"
                        | "map"
                        | "export"
                        | "export-preset"
                ),
                "请先停止使用本局，再修改库或快捷键"
            );
        }
        if cmd != "merge" && cmd != "shift" {
            self.pending_insert = None;
        }
        if matches!(
            cmd,
            "new" | "open" | "copy" | "load" | "preset" | "extract" | "remove"
        ) && m.get_dirty()
            && !self.id().is_empty()
        {
            bail!("当前草稿未保存。请保存或点击放弃草稿后再切换");
        }
        match cmd {
            "arm" => self.arm(&m)?,
            "new-battle" => {
                self.disarm(&m);
                self.arm(&m)?;
            }
            "run" => {
                ensure!(
                    !self.id().is_empty() && !m.get_dirty(),
                    "请先选择已保存的模块"
                );
                if self.request.is_none() {
                    self.freeze(&m, None)?;
                }
                self.launch(ui)?;
            }
            "new" => {
                m.set_editing(true);
                ui.set_editor_mode(true);
                self.load(&m, new_document(&unique_id()), None);
                m.set_notice("新模块 · 填写标题和关卡，应用后添加相对帧动作".into());
            }
            "discard" => {
                let saved = self.saved.clone();
                let path = self.path.clone();
                self.load(&m, saved, path);
                m.set_notice("已放弃当前模块的未保存修改".into());
            }
            "copy" => {
                ensure!(self.doc["schema_version"] == 1, "请选择第一版模块");
                let mut doc = self.doc.clone();
                doc["id"] = json!(unique_id());
                doc["revision"] = json!(1);
                m.set_editing(true);
                ui.set_editor_mode(true);
                self.load(&m, doc, None);
                m.set_notice("副本拥有独立标识，请另存为新文件".into());
            }
            "open" => {
                let Some(path) = open_path() else {
                    return Ok(());
                };
                let doc = parse_module(&fs::read_to_string(&path)?).map_err(err)?;
                let indexed = self.library.index(&path, &doc);
                self.load(&m, doc, Some(path));
                self.draw(&m);
                if let Err(e) = indexed {
                    m.set_notice(format!("只读打开。{e}").into());
                    return Ok(());
                }
                m.set_notice("已导入模块，快捷键默认关闭。".into());
            }
            "load" => {
                let doc = self.library.current(arg)?.clone();
                let path = self.library.entries[arg].path.clone();
                self.load(&m, doc, Some(path));
                self.draw(&m);
                m.set_notice(
                    if self.request.is_some() {
                        "已切换模块，请选定预设并核对候选格"
                    } else {
                        "已切换模块，未锁定运行起点"
                    }
                    .into(),
                );
            }
            "save" => {
                ensure!(
                    m.get_editing() && !self.id().is_empty(),
                    "请先新建或打开模块"
                );
                if m.get_advanced() {
                    self.edit(&m, "apply", "")?;
                }
                let Some(path) = self.path.clone().or_else(|| save_path(false)) else {
                    return Ok(());
                };
                ensure!(
                    self.services.editor.borrow().path() != Some(path.as_path()),
                    "不能覆盖当前普通作业"
                );
                let next = self.library.save(&path, &self.doc)?;
                self.load(&m, next, Some(path));
                m.set_notice("模块已保存。旧修订预设需核对后重新保存。".into());
            }
            "export" | "export-preset" => {
                let preset = cmd == "export-preset";
                let Some(path) = save_path(preset) else {
                    return Ok(());
                };
                ensure!(
                    self.services.editor.borrow().path() != Some(path.as_path()),
                    "不能覆盖当前普通作业"
                );
                ensure!(
                    !self
                        .library
                        .entries
                        .values()
                        .any(|entry| entry.path == path),
                    "请选新的导出路径，避免覆盖库中文件"
                );
                if !preset && self.doc["schema_version"] != 1 {
                    let original = self
                        .path
                        .as_ref()
                        .ok_or_else(|| anyhow!("请选择有效的模块文件"))?;
                    ensure!(original != &path, "请选择新的文件名");
                    atomic_write(&path, &fs::read(original)?)?;
                    m.set_notice("未知版本已按原始字节另存".into());
                    return Ok(());
                }
                let value = if preset {
                    serde_json::to_value(self.library.active(&self.preset)?)?
                } else if self.doc["schema_version"] == 1 {
                    self.library.bundle(&self.doc)?
                } else {
                    self.doc.clone()
                };
                atomic_write(&path, &serde_json::to_vec_pretty(&value)?)?;
                m.set_notice("已导出数据，未包含本地快捷键和头像".into());
            }
            "favorite" | "tags" | "remove" => {
                let id = self.id().to_owned();
                ensure!(self.library.entries.contains_key(&id), "模块不在库中");
                if cmd == "remove" {
                    self.library.remove(&id)?;
                    self.load(&m, Value::Null, None);
                    m.set_notice("已移出库，源文件保留".into());
                } else {
                    self.library.update(|lib| {
                        let e = lib.entries.get_mut(&id).unwrap();
                        if cmd == "tags" {
                            e.tags = m.get_tags().to_string()
                        } else {
                            e.favorite = !e.favorite
                        }
                    })?;
                    self.list(&m);
                }
            }
            "search" => self.list(&m),
            "preset" => self.use_preset(&m, arg)?,
            "save-preset" => {
                let mut values = self
                    .library
                    .presets
                    .get(&self.preset)
                    .map_or(json!({}), |p| p.values.clone());
                let params = self.doc["parameters"].as_array();
                values
                    .as_object_mut()
                    .ok_or_else(|| anyhow!("预设不是参数对象"))?
                    .retain(|id, _| params.is_some_and(|ps| ps.iter().any(|p| p["id"] == *id)));
                for (k, v) in self.parameters().as_object().unwrap() {
                    values[k] = v.clone();
                }
                let id = self.id().to_owned();
                ensure!(
                    self.doc == self.saved && *self.library.current(&id)? == self.doc,
                    "请先保存模块"
                );
                let title = m.get_preset();
                self.preset = self.library.save_preset(&id, &title, values)?;
                self.overrides.clear();
                self.inputs(&m);
                self.list(&m);
                m.set_notice("已保存具名预设。鼠标来源将在触发时重新读取。".into());
            }
            "bind" => {
                ensure!(!m.get_editing(), "编辑模式不访问 AFA 和快捷键");
                let key = m.get_key().trim().to_ascii_uppercase();
                let number = key
                    .strip_prefix('F')
                    .ok_or_else(|| anyhow!("请输入 F1 到 F24"))?
                    .parse::<u8>()?;
                let stage = m.get_stage().to_string();
                ensure!(!stage.trim().is_empty(), "请先指定关卡");
                let mut group = self.library.groups.get(&stage).cloned().unwrap_or_default();
                if arg == "clear" {
                    group.remove(&number);
                } else {
                    let target = if arg == "preset" {
                        self.library.active(&self.preset)?;
                        self.preset.clone()
                    } else {
                        arg.to_string()
                    };
                    ensure!(!group.contains_key(&number), "F{number} 已占用，请先解绑");
                    group.retain(|_, v| *v != target);
                    group.insert(number, target);
                    module_keys::validate(&group)?;
                }
                self.library.update(|lib| {
                    lib.groups.insert(stage, group);
                })?;
                self.list(&m);
                m.set_notice("已保存本关的快捷键，本局启用后生效。".into());
            }
            "value" => {
                let (id, v) = arg.split_once('=').ok_or_else(|| anyhow!("需要参数标识"))?;
                self.overrides.insert(id.into(), v.into());
                self.invalidate(&m);
            }
            "cursor" => {
                self.overrides
                    .insert(arg.into(), json!({"source":"cursor"}).to_string());
                self.inputs(&m);
                self.invalidate(&m);
            }
            "choose-tile" => {
                m.set_picked(arg.into());
                m.set_notice("在下方地图点选一个格子".into());
            }
            "tile" | "record" => {
                let loc = tile(&input(arg)).map_err(err)?;
                ensure!(
                    self.level.as_ref().is_some_and(
                        |l| l.key.stage_id == m.get_stage().as_str() && l.tile(loc).is_some()
                    ),
                    "请重新载入地图"
                );
                m.set_cell(arg.into());
                if cmd == "record" {
                    if let Some(b) = &self.battle {
                        if let Some(e) = b
                            .field
                            .lock()
                            .unwrap()
                            .entries
                            .iter()
                            .find(|e| e.location == loc)
                        {
                            m.set_actor(e.name.clone().into());
                        }
                    }
                }
                if !m.get_picked().is_empty() {
                    self.overrides
                        .insert(m.get_picked().to_string(), arg.into());
                    m.set_picked("".into());
                    self.inputs(&m);
                } else if m.get_editing() {
                    m.set_position(arg.into());
                }
                self.draw(&m);
                self.invalidate(&m);
            }
            "register" | "unregister" | "clear" | "manual" => {
                let battle = self
                    .battle
                    .as_ref()
                    .ok_or_else(|| anyhow!("请先启用本局"))?;
                let mut field = battle.field.lock().unwrap();
                if cmd == "clear" {
                    field.entries.clear()
                } else if cmd == "manual" {
                    field.invalidate()
                } else {
                    let location = tile(&input(&m.get_cell())).map_err(err)?;
                    if cmd == "register" {
                        let pause = Pause::capture(&*self.services.ruler)?;
                        let name = m.get_actor().trim().to_string();
                        ensure!(!name.is_empty(), "请填写登记名称");
                        field.register(name, location, pause.frame, "手动登记".into(), true);
                        field.pause = pause.epoch.pause;
                    } else {
                        field.entries.retain(|e| e.location != location);
                    }
                }
                drop(field);
                self.records(&m);
                self.invalidate(&m);
            }
            "map" => {
                self.invalidate(&m);
                self.map(&m)?;
                m.set_notice("已加载地图。青色地面，紫色高台，深灰不可部署。".into());
            }
            "reset" => {
                self.reset_inputs(&m);
                self.inputs(&m);
                self.invalidate(&m);
            }
            "preview" | "ruler" => {
                self.invalidate(&m);
                if cmd == "ruler" {
                    m.set_start(
                        self.services
                            .ruler
                            .latest()
                            .ok_or_else(|| anyhow!("尺子无样本"))?
                            .total_elapsed_frames
                            .to_string()
                            .into(),
                    )
                }
                if self.services.pack.borrow().is_some()
                    && self
                        .level
                        .as_ref()
                        .is_none_or(|l| l.key.stage_id != m.get_stage().as_str())
                {
                    self.map(&m)?;
                }
                let output = self.preview(&m, frame(&m.get_start())?, false)?;
                m.set_notice(
                    if output.job().is_err() {
                        "空模块或纯注释仅供预览"
                    } else if self.level.is_none() {
                        "已展开，未载入地图，尚未检查地形与投影。"
                    } else {
                        "已展开并检查地图、时间和目标"
                    }
                    .into(),
                );
            }
            "use-deployment" => {
                let index = selected_index(&self.doc, &m)?;
                ensure!(
                    self.doc["actions"][index]["type"] == "Deploy",
                    "请先选择部署动作"
                );
                m.set_target(m.get_action_id());
                m.set_position("".into());
                m.set_operator("".into());
                m.set_notice("已选定部署实例。填写偏移后点击 + 技能 或 + 撤退。".into());
            }
            "advanced" => {
                m.set_advanced(!m.get_advanced());
            }
            "select" => {
                let id = arg.split('/').nth(1).unwrap_or(arg);
                m.set_action_id(id.into());
                self.form(&m);
            }
            "extract" => self.extract(&m)?,
            "merge" | "shift" => self.insert(
                ui,
                if cmd == "shift" {
                    InsertMode::Shift
                } else {
                    InsertMode::Merge
                },
            )?,
            _ => self.edit(&m, cmd, arg)?,
        }
        Ok(())
    }
}
#[cfg(windows)]
fn open_path() -> Option<PathBuf> {
    pick_open_file(
        "操作模块 (*.module.json)\0*.module.json\0\0",
        "导入操作模块",
    )
    .map(Into::into)
}
#[cfg(windows)]
fn save_path(preset: bool) -> Option<PathBuf> {
    if preset {
        pick_save_path("参数预设\0*.json\0\0", "导出预设", "json")
    } else {
        pick_save_path("操作模块\0*.module.json\0\0", "保存模块", "module.json")
    }
    .map(Into::into)
}
#[cfg(not(windows))]
fn open_path() -> Option<PathBuf> {
    None
}
#[cfg(not(windows))]
fn save_path(_: bool) -> Option<PathBuf> {
    None
}

pub(super) fn bind(ui: &MainWindow, services: Services) -> slint::Timer {
    let (library, notice) = Library::load();
    install(ui, services, library, notice)
}
pub(super) fn install(
    ui: &MainWindow,
    services: Services,
    library: Library,
    notice: String,
) -> slint::Timer {
    let m = ui.global::<Modules>();
    m.set_notice(notice.into());
    let state = Rc::new(RefCell::new(Controller {
        services,
        library,
        doc: Value::Null,
        path: None,
        saved: Value::Null,
        undo: vec![],
        redo: vec![],
        chosen: BTreeSet::new(),
        level: None,
        battle: None,
        request: None,
        serial: 0,
        active: None,
        stopping: false,
        preset: String::new(),
        overrides: HashMap::new(),
        pending_insert: None,
    }));
    let weak = ui.as_weak();
    let controller = state.clone();
    m.on_command(move |cmd, arg| {
        let Some(ui) = weak.upgrade() else { return };
        let m = ui.global::<Modules>();
        let Ok(mut controller) = controller.try_borrow_mut() else {
            return;
        };
        if let Err(e) = controller.command(&ui, &cmd, &arg) {
            m.set_notice(format!("{e:#}").into());
        }
    });
    let weak = ui.as_weak();
    let controller = state.clone();
    m.on_invalidate(move || {
        if let (Some(ui), Ok(mut controller)) = (weak.upgrade(), controller.try_borrow_mut()) {
            let m = ui.global::<Modules>();
            controller.pending_insert = None;
            controller.invalidate(&m);
        }
    });
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(32),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Ok(mut state) = state.try_borrow_mut() {
                if let Err(e) = state.tick(&ui) {
                    ui.global::<Modules>().set_notice(format!("{e:#}").into());
                }
            }
        },
    );
    timer
}
