//! 单局位置只保存在内存里。只有运行器确认或玩家登记才能作为下一次调用的依据。
use crate::runner::to_view;
use anyhow::{ensure, Result};
use repl_capture::{ClientGeometry, GameWindow};
use repl_core::{Action, ActionType, Point};
use repl_frames::{source::Epoch, FrameSource};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub location: Point,
    pub frame: i64,
    pub source: String,
    pub confirmed: bool,
}
#[derive(Debug, Default)]
pub struct Battlefield {
    pub entries: Vec<Entry>,
    pub last_deploy: Option<Instant>,
    pub pause: u64,
}
impl Battlefield {
    pub fn register(
        &mut self,
        name: String,
        location: Point,
        frame: i64,
        source: String,
        confirmed: bool,
    ) {
        self.entries.retain(|entry| entry.location != location);
        self.entries.push(Entry {
            name,
            location,
            frame,
            source,
            confirmed,
        });
    }
    pub fn invalidate(&mut self) {
        for entry in &mut self.entries {
            entry.confirmed = false
        }
    }
    pub fn known(&self) -> Vec<(String, Point)> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.confirmed
                    && !self
                        .entries
                        .iter()
                        .any(|other| other.name == entry.name && !other.confirmed)
            })
            .map(|entry| (entry.name.clone(), entry.location))
            .collect()
    }
    pub fn record(&mut self, action: &Action, id: u64, confirmed: bool) {
        let Some(location) = action.location else {
            return;
        };
        let source = format!("模块 #{id}");
        match action.kind {
            ActionType::Deploy => {
                self.register(
                    action.name.clone(),
                    location,
                    action.frame,
                    source,
                    confirmed,
                );
                self.last_deploy = Some(Instant::now());
            }
            ActionType::Retreat if confirmed => self.entries.retain(|e| e.location != location),
            ActionType::Retreat | ActionType::UseSkill if !confirmed => {
                if let Some(entry) = self.entries.iter_mut().find(|e| e.location == location) {
                    entry.confirmed = false;
                } else {
                    self.register(action.name.clone(), location, action.frame, source, false)
                }
            }
            _ => (),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    pub frame: i64,
    pub sample: u64,
    pub epoch: Epoch,
}
impl Pause {
    pub fn capture(frames: &dyn FrameSource) -> Result<Self> {
        let epoch = frames.epoch();
        let snapshot = frames
            .latest()
            .ok_or_else(|| anyhow::anyhow!("尺子没有样本"))?;
        let view = to_view(&snapshot);
        ensure!(
            frames.status().is_connected() && epoch == frames.epoch(),
            "尺子连接或暂停状态变化，请重新触发"
        );
        ensure!(
            view.trustworthy
                && view.in_battle
                && view.paused == Some(true)
                && view.one_x
                && view.elapsed >= 0
                && snapshot.frame_id.is_some(),
            "需要战斗内可信一倍速暂停、无遮挡并带 frame_id 的尺子样本"
        );
        Ok(Self {
            frame: view.elapsed,
            sample: view.frame_id,
            epoch,
        })
    }
    pub fn check(self, frames: &dyn FrameSource) -> Result<Self> {
        let now = Self::capture(frames)?;
        ensure!(
            self.epoch == now.epoch && self.frame == now.frame && now.sample >= self.sample,
            "起点已变化（F{} → F{}）或连接重建，请重新触发",
            self.frame,
            now.frame
        );
        Ok(now)
    }
}
#[derive(Debug, Clone)]
pub struct ModuleStart {
    pub id: u64,
    pub pause: Pause,
    pub window: GameWindow,
    pub geometry: ClientGeometry,
    pub dpi: u32,
    pub field: Arc<Mutex<Battlefield>>,
}
#[cfg(windows)]
pub fn dpi(window: GameWindow) -> u32 {
    use windows::Win32::{Foundation::HWND, UI::HiDpi::GetDpiForWindow};
    unsafe { GetDpiForWindow(HWND(window.raw_handle() as _)) }
}
#[cfg(not(windows))]
pub fn dpi(_: GameWindow) -> u32 {
    96
}
impl ModuleStart {
    pub fn valid(&self, frames: &dyn FrameSource) -> bool {
        let epoch = frames.epoch();
        frames.status().is_connected()
            && self.pause.epoch.connection == epoch.connection
            && self.pause.epoch.battle == epoch.battle
            && self.window.geometry().is_ok_and(|g| g == self.geometry)
            && dpi(self.window) == self.dpi
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use repl_frames::{source::fake::FakeFrameSource, Snapshot};
    use std::time::Duration;
    fn sample(frame: i64, id: u64) -> Snapshot {
        serde_json::from_value(serde_json::json!({"battleState":"1x_paused","frameId":id,"isRunning":true,"currentFrame":2,"totalElapsedFrames":frame})).unwrap()
    }
    #[test]
    fn freeze_detects_intervening_bad_samples_and_disconnect() {
        for base in [0, 1280] {
            let source = FakeFrameSource::new([
                sample(base, 1),
                sample(base, 1),
                sample(base, 2),
                sample(base + 1, 3),
            ]);
            source.wait_next(0, Duration::ZERO).unwrap();
            let locked = Pause::capture(&source).unwrap();
            assert_eq!(locked.check(&source).unwrap().sample, 1);
            source.wait_next(1, Duration::ZERO).unwrap();
            assert_eq!(locked.check(&source).unwrap().sample, 2);
            let mut changed = locked;
            changed.epoch.connection += 1;
            assert!(changed.check(&source).is_err());
            source.wait_next(2, Duration::ZERO).unwrap();
            assert!(locked.check(&source).is_err());
            let mut epoch = Epoch::default();
            let mut missing = sample(base, 2);
            missing.frame_id = None;
            epoch.observe(None, &missing);
            assert_ne!(epoch, locked.epoch);
            assert!(source.sent.lock().unwrap().is_empty());
        }
    }
    #[test]
    fn same_name_and_partial_failure_keep_distinct_instances() {
        let mut field = Battlefield::default();
        let mut action = repl_core::Copilot::parse(include_str!("../../../examples/test1.json"))
            .unwrap()
            .actions
            .remove(0);
        field.record(&action, 1, true);
        action.location = Some(Point::ZERO);
        field.record(&action, 1, false);
        assert!(field.known().is_empty(), "同名待核对时不能按名称猜测");
        assert_eq!(field.entries.len(), 2);
        field.record(&action, 1, true);
        assert_eq!(field.known().len(), 2);
        action.kind = ActionType::Retreat;
        field.record(&action, 2, true);
        assert_eq!(field.entries.len(), 1);
        field.invalidate();
        assert!(field.known().is_empty());
    }
}
