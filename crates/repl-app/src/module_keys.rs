//! 工作线程只捕获快捷请求，不执行作业。离开游戏前台时释放键位。
use anyhow::{ensure, Result};
use repl_app::battle_context::{dpi, Pause};
use repl_capture::{ClientGeometry, GameWindow};
use repl_core::Point;
use repl_frames::FrameSource;
use repl_input::{AfaController, AfaHotkey, GameKeys, KeyCode};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};

#[derive(Debug)]
pub struct Trigger {
    pub preset: String,
    pub pause: Pause,
    pub geometry: ClientGeometry,
    pub dpi: u32,
    pub point: Option<Point>,
}
pub enum Signal {
    Trigger(Trigger),
    Stop,
    Error(String),
}

pub fn validate(group: &BTreeMap<u8, String>) -> Result<()> {
    if group.is_empty() {
        return Ok(());
    }
    let controller = AfaController::discover()?;
    let afa = controller.bindings();
    let game = GameKeys::load();
    for number in group.keys() {
        let key = KeyCode::function(*number).ok_or_else(|| anyhow::anyhow!("只支持 F1 到 F24"))?;
        ensure!(
            ![
                afa.press_pause,
                afa.release_pause,
                afa.pause_skill,
                afa.pause_retreat,
                afa.step_one_x
            ]
            .contains(&AfaHotkey::Keyboard(key)),
            "F{number} 与 AFA 热键冲突"
        );
        ensure!(
            !game.iter().any(|(_, code)| code == key),
            "F{number} 与游戏键位冲突"
        );
    }
    Ok(())
}

pub struct Listener {
    pub signals: mpsc::Receiver<Signal>,
    pub busy: Arc<AtomicBool>,
    exit: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.exit.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Listener {
    pub fn start(
        window: GameWindow,
        ruler: Arc<dyn FrameSource>,
        group: BTreeMap<u8, String>,
    ) -> Result<Self> {
        validate(&group)?;
        let (tx, signals) = mpsc::channel();
        let busy = Arc::new(AtomicBool::new(false));
        let exit = Arc::new(AtomicBool::new(false));
        let occupied = busy.clone();
        let done = exit.clone();
        let worker = thread::Builder::new()
            .name("module-keys".into())
            .spawn(move || {
                #[cfg(windows)]
                {
                    use windows::Win32::Foundation::POINT;
                    use windows::Win32::UI::{
                        Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT},
                        WindowsAndMessaging::{
                            GetCursorPos, PeekMessageW, MSG, PM_REMOVE, WM_HOTKEY,
                        },
                    };
                    let _dpi = repl_capture::window::DpiScope::enter();
                    let mut registered = Vec::new();
                    loop {
                        let foreground = window.is_foreground();
                        let stopping = done.load(Ordering::Acquire);
                        if stopping || !foreground {
                            for key in registered.drain(..) {
                                let _ = unsafe { UnregisterHotKey(None, key) };
                            }
                            if stopping {
                                break;
                            }
                        } else if registered.is_empty() {
                            for &number in group.keys() {
                                let id = i32::from(number);
                                let code = KeyCode::function(number).unwrap();
                                if let Err(error) = unsafe {
                                    RegisterHotKey(None, id, MOD_NOREPEAT, u32::from(code.0))
                                } {
                                    let _ = tx.send(Signal::Error(format!(
                                        "F{number} 系统注册失败，已停用本局快捷键。{error}"
                                    )));
                                    done.store(true, Ordering::Release);
                                    break;
                                }
                                registered.push(id);
                            }
                        }
                        let mut msg = MSG::default();
                        while unsafe {
                            PeekMessageW(&mut msg, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE)
                        }
                        .as_bool()
                        {
                            let Some(target) = group.get(&(msg.wParam.0 as u8)) else {
                                continue;
                            };
                            if !foreground
                                || !window.is_foreground()
                                || done.load(Ordering::Acquire)
                            {
                                continue;
                            }
                            if target == "@stop" {
                                if occupied.load(Ordering::Acquire) {
                                    let _ = tx.send(Signal::Stop);
                                }
                                continue;
                            }
                            if !reserve(&occupied, true) {
                                continue;
                            }
                            let event = (|| -> Result<Trigger> {
                                let pause = Pause::capture(&*ruler)?;
                                let geometry = window.geometry()?;
                                let mut screen = POINT::default();
                                let point = unsafe { GetCursorPos(&mut screen) }
                                    .ok()
                                    .map(|_| Point::new(screen.x, screen.y) - geometry.origin);
                                ensure!(window.is_foreground(), "游戏已失去焦点");
                                Ok(Trigger {
                                    preset: target.clone(),
                                    pause,
                                    point,
                                    geometry,
                                    dpi: dpi(window),
                                })
                            })();
                            let _ = tx.send(match event {
                                Ok(event) => Signal::Trigger(event),
                                Err(e) => Signal::Error(e.to_string()),
                            });
                        }
                        thread::sleep(Duration::from_millis(8));
                    }
                }
            })?;
        Ok(Self {
            signals,
            busy,
            exit,
            thread: Some(worker),
        })
    }
}
fn reserve(busy: &AtomicBool, foreground: bool) -> bool {
    foreground
        && busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_queue_or_background_trigger() {
        let busy = AtomicBool::new(false);
        assert!(!reserve(&busy, false));
        assert!(reserve(&busy, true));
        assert!(!reserve(&busy, true));
        busy.store(false, Ordering::Release);
        assert!(reserve(&busy, true));
    }
}
