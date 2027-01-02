//! 文件只存模块数据，快捷键、收藏和预设只属于本机。旧修订供依赖解析。
use crate::config::{atomic_write, config_dir};
use anyhow::{anyhow, ensure, Result};
use repl_core::operation_module::{identifier, parse_module};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub fn unique_id() -> String {
    format!(
        "m{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub doc: Value,
    pub tags: String,
    pub favorite: bool,
    pub recent: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preset {
    pub preset_id: String,
    pub module_id: String,
    pub revision: u64,
    pub title: String,
    pub values: Value,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Library {
    pub entries: BTreeMap<String, Entry>,
    pub presets: BTreeMap<String, Preset>,
    pub groups: BTreeMap<String, BTreeMap<u8, String>>,
    pub history: Vec<Value>,
    #[serde(skip)]
    path: PathBuf,
}
impl Library {
    pub fn load() -> (Self, String) {
        let path = config_dir().join("module-library.json");
        match Self::read(&path) {
            Ok(data) => (data, String::new()),
            Err(error) => {
                let recovery = config_dir().join("module-library.recovered.json");
                let mut library = Self::read(&recovery).unwrap_or_default();
                library.path = recovery;
                (
                    library,
                    format!("模块索引损坏，保留原文件。请重新导入模块。{error}"),
                )
            }
        }
    }
    fn read(path: &Path) -> Result<Self> {
        let mut value: Self = if path.exists() {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            Self::default()
        };
        value.path = path.into();
        Ok(value)
    }
    pub fn update(&mut self, operation: impl FnOnce(&mut Self)) -> Result<()> {
        let mut copy = self.clone();
        operation(&mut copy);
        atomic_write(&self.path, &serde_json::to_vec_pretty(&copy)?)?;
        *self = copy;
        Ok(())
    }
    pub fn current(&self, id: &str) -> Result<&Value> {
        let entry = self
            .entries
            .get(id)
            .ok_or_else(|| anyhow!("模块 {id} 已移出库"))?;
        let disk = parse_module(&fs::read_to_string(&entry.path)?).map_err(anyhow::Error::msg)?;
        ensure!(
            entry.doc == disk,
            "模块 {id} 已在外部改变，库中 r{}，磁盘 r{}。请重新导入并确认预设",
            entry.doc["revision"],
            disk["revision"]
        );
        Ok(&entry.doc)
    }
    pub fn active(&self, id: &str) -> Result<&Preset> {
        let preset = self.presets.get(id).ok_or_else(|| anyhow!("预设已失效"))?;
        let doc = self.current(&preset.module_id)?;
        ensure!(
            doc["revision"] == preset.revision,
            "预设 {} 仍绑定 r{}，当前 r{}，请核对并重新保存",
            preset.title,
            preset.revision,
            doc["revision"]
        );
        Ok(preset)
    }
    pub fn index(&mut self, path: &Path, doc: &Value) -> Result<()> {
        let id = identifier(&doc["id"])
            .map_err(anyhow::Error::msg)?
            .to_owned();
        ensure!(
            doc["schema_version"] == 1 && doc["revision"].as_u64().unwrap_or_default() > 0,
            "不支持该修订或版本，允许只读查看"
        );
        let old = self.entries.get(&id).cloned();
        let mut entry = old.clone().unwrap_or_else(|| Entry {
            path: path.into(),
            doc: Value::Null,
            tags: String::new(),
            favorite: false,
            recent: 0,
        });
        if let Some(old) = &old {
            ensure!(
                old.doc == *doc
                    || (old.path == path
                        && doc["revision"].as_u64() > old.doc["revision"].as_u64()),
                "标识 {id} 冲突，库中 r{}，文件 r{}，请复制为新模块",
                old.doc["revision"],
                doc["revision"]
            );
        }
        entry.path = path.into();
        entry.doc = doc.clone();
        self.update(|copy| {
            if let Some(old) = old.filter(|e| e.doc != *doc) {
                copy.history.push(old.doc);
                for group in copy.groups.values_mut() {
                    group.retain(|_, p| {
                        copy.presets
                            .get(p)
                            .is_none_or(|preset| preset.module_id != id)
                    });
                }
            }
            copy.entries.insert(id, entry);
        })
    }
    pub fn save(&mut self, path: &Path, doc: &Value) -> Result<Value> {
        ensure!(
            path.file_name()
                .is_some_and(|s| s.to_string_lossy().to_lowercase().ends_with(".module.json")),
            "文件名须以 .module.json 结尾"
        );
        ensure!(
            doc["schema_version"] == 1 && doc["kind"] == "operation_module",
            "未知格式只能原样导出"
        );
        let id = identifier(&doc["id"]).map_err(anyhow::Error::msg)?;
        ensure!(
            !self
                .entries
                .iter()
                .any(|(key, e)| key != id && e.path == path),
            "此路径已属于其他模块，请另存副本"
        );
        ensure!(
            !path.exists() || self.entries.contains_key(id),
            "新模块需要独立的文件名，请选择尚未使用的路径"
        );
        let mut next = doc.clone();
        if let Some(entry) = self.entries.get(id) {
            ensure!(entry.path == path, "同标识已存在，请复制为新模块或导出副本");
            self.current(id)?;
            next["revision"] = json!(entry.doc["revision"]
                .as_u64()
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| anyhow!("修订号溢出"))?);
        }
        let old = if path.exists() {
            Some(fs::read(path)?)
        } else {
            None
        };
        atomic_write(path, &serde_json::to_vec_pretty(&next)?)?;
        if let Err(error) = self.index(path, &next) {
            if let Some(original) = old {
                atomic_write(path, &original)?
            } else {
                fs::remove_file(path)?
            }
            return Err(error);
        }
        Ok(next)
    }
    pub fn save_preset(&mut self, module_id: &str, title: &str, values: Value) -> Result<String> {
        ensure!(
            !title.trim().is_empty() && values.is_object(),
            "请输入预设名称及参数"
        );
        let revision = self.current(module_id)?["revision"]
            .as_u64()
            .ok_or_else(|| anyhow!("修订号无效"))?;
        let id = self
            .presets
            .values()
            .find(|p| p.module_id == module_id && p.title == title)
            .map_or_else(unique_id, |p| p.preset_id.clone());
        let preset = Preset {
            preset_id: id.clone(),
            module_id: module_id.into(),
            revision,
            title: title.into(),
            values,
        };
        self.update(|copy| {
            copy.presets.insert(id.clone(), preset);
        })?;
        Ok(id)
    }
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.update(|copy| {
            copy.entries.remove(id);
            copy.presets.retain(|_, p| p.module_id != id);
            for group in copy.groups.values_mut() {
                group.retain(|_, p| p.starts_with('@') || copy.presets.contains_key(p));
            }
        })
    }
    pub fn bundle(&self, doc: &Value) -> Result<Value> {
        let mut result = doc.clone();
        ensure!(doc["kind"] == "operation_module", "请先新建或打开模块");
        let mut declared = HashSet::new();
        for dep in doc["dependencies"].as_array().into_iter().flatten() {
            let key = (
                identifier(&dep["id"]).map_err(anyhow::Error::msg)?,
                dep["revision"]
                    .as_u64()
                    .ok_or_else(|| anyhow!("缺少依赖版本"))?,
            );
            ensure!(declared.insert(key), "重复的嵌套依赖 {} r{}", key.0, key.1);
        }
        let mut pending = vec![doc];
        let mut seen = HashSet::new();
        let mut dependencies = Vec::new();
        while let Some(parent) = pending.pop() {
            for action in parent["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["type"] == "Call")
            {
                let id = identifier(&action["module_id"]).map_err(anyhow::Error::msg)?;
                let revision = action["revision"]
                    .as_u64()
                    .ok_or_else(|| anyhow!("子模块缺修订"))?;
                if !seen.insert((id, revision)) {
                    continue;
                }
                ensure!(seen.len() <= 4096, "依赖数量超限");
                let found = parent["dependencies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(doc["dependencies"].as_array().into_iter().flatten())
                    .chain(&self.history)
                    .find(|d| d["id"] == id && d["revision"] == revision);
                let child = if let Some(found) = found {
                    found
                } else {
                    let current = self.current(id)?;
                    ensure!(current["revision"] == revision, "缺少依赖 {id} r{revision}");
                    current
                };
                pending.push(child);
                let mut flat = child.clone();
                flat.as_object_mut()
                    .ok_or_else(|| anyhow!("无效依赖"))?
                    .remove("dependencies");
                dependencies.push(flat);
            }
        }
        if !dependencies.is_empty() {
            result["dependencies"] = Value::Array(dependencies)
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_files_survive_upgrade_recovery_and_removing_the_library() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(unique_id());
        let legacy = [
            (
                "config.json",
                r#"{"initial_gap_ms":12,"disclaimer_accepted":true}"#,
            ),
            ("bindings.json", r#"{"profiles":{}}"#),
            (
                "ordinary.json",
                include_str!("../../../examples/test1.json"),
            ),
        ];
        for (file, contents) in legacy {
            atomic_write(&root.join(file), contents.as_bytes()).unwrap();
        }
        let index = root.join("module-library.json");
        let source = root.join("short-block.module.json");
        let mut library = Library::read(&index).unwrap();
        let doc = parse_module(include_str!("../../../examples/short-block.module.json")).unwrap();
        library.save(&source, &doc).unwrap();
        let preset = library
            .save_preset(
                "short-block",
                "短挡",
                json!({"duration":15,"tile":{"source":"cursor"}}),
            )
            .unwrap();
        library
            .update(|lib| {
                lib.groups
                    .entry("main_01-07".into())
                    .or_default()
                    .insert(1, preset.clone());
            })
            .unwrap();
        let mut reopened = Library::read(&index).unwrap();
        assert_eq!(
            reopened.active(&preset).unwrap().values["tile"]["source"],
            "cursor"
        );
        reopened.save(&source, &doc).unwrap();
        assert!(reopened.groups["main_01-07"].is_empty());
        assert_eq!(reopened.history[0], doc);
        let bytes = fs::read(&source).unwrap();
        atomic_write(&index, b"broken index").unwrap();
        assert!(Library::read(&index).is_err());
        let recovery = root.join("module-library.recovered.json");
        let mut recovered = Library::read(&recovery).unwrap();
        recovered
            .index(
                &source,
                &parse_module(&fs::read_to_string(&source).unwrap()).unwrap(),
            )
            .unwrap();
        assert!(recovered.groups.is_empty());
        assert_eq!(recovered.current("short-block").unwrap()["revision"], 2);
        fs::remove_file(recovery).unwrap();
        fs::remove_file(index).unwrap();
        assert!(
            serde_json::from_slice::<crate::Config>(&fs::read(root.join("config.json")).unwrap())
                .unwrap()
                .disclaimer_accepted
        );
        assert!(serde_json::from_slice::<crate::BindingStore>(
            &fs::read(root.join("bindings.json")).unwrap()
        )
        .is_ok());
        assert_eq!(
            repl_core::JobDocument::parse(&fs::read_to_string(root.join("ordinary.json")).unwrap())
                .unwrap()
                .compile()
                .unwrap()
                .actions
                .len(),
            6
        );
        for (file, contents) in legacy {
            assert_eq!(fs::read(root.join(file)).unwrap(), contents.as_bytes());
            fs::remove_file(root.join(file)).unwrap();
        }
        assert_eq!(fs::read(&source).unwrap(), bytes);
        fs::remove_file(source).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn bundled_calls_use_archived_revisions_after_updates() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(unique_id());
        let source = root.join("child.module.json");
        let index = root.join("index.json");
        let mut lib = Library::read(&index).unwrap();
        let doc = parse_module(include_str!("../../../examples/short-block.module.json")).unwrap();
        lib.save(&source, &doc).unwrap();
        let mut edited = doc.clone();
        edited["title"] = json!("修改标题");
        lib.save(&source, &edited).unwrap();
        let mut parent = repl_core::operation_module::new_document("parent");
        parent["actions"] = json!([{"type":"Call","id":"first","module_id":"short-block","revision":1,"at":0,"values":{"tile":[2,3]}}]);
        let bundle = lib.bundle(&parent).unwrap();
        assert_eq!(bundle["dependencies"][0], doc);
        let output = repl_core::operation_module::expand(
            &bundle,
            &repl_core::operation_module::Invocation::new("main_01-07", 1280),
        )
        .unwrap();
        assert_eq!(output.rows[1].action["frame"], 1295);
        fs::remove_file(source).unwrap();
        fs::remove_file(index).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn persistence_failure_revision_and_removal_are_isolated() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(unique_id());
        let path = root.join("x.module.json");
        let index = root.join("index.json");
        let mut lib = Library::read(&index).unwrap();
        let doc = lib
            .save(&path, &repl_core::operation_module::new_document("x"))
            .unwrap();
        let id = lib
            .save_preset("x", "十五", json!({"duration":15}))
            .unwrap();
        let mut values = lib.active(&id).unwrap().values.clone();
        values["duration"] = json!(30);
        assert_eq!(lib.active(&id).unwrap().values["duration"], 15);
        lib.path = path.join("bad");
        assert!(lib.save_preset("x", "十五", values).is_err());
        assert!(lib.save(&path, &doc).is_err());
        let mut reopened = Library::read(&index).unwrap();
        assert_eq!(reopened.active(&id).unwrap().values["duration"], 15);
        reopened.save(&path, &doc).unwrap();
        assert!(reopened.active(&id).is_err());
        reopened.remove("x").unwrap();
        assert!(path.exists());
        fs::remove_file(path).unwrap();
        fs::remove_file(index).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
