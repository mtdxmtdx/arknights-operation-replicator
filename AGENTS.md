# Arknights Operation Replicator — AGENTS.md

## 项目定位

把带绝对逻辑帧 `frame` 的 MAA copilot 作业在《明日方舟》PC 客户端上帧精确复刻。
ArknightsCostBarRuler 通过 `ws://127.0.0.1:2606` 提供唯一帧真源。

## 构建与运行

```powershell
cargo build --release
# 游戏为高完整性级别；AFA、尺子和本程序均由用户以管理员身份启动
.\target\release\repl-app.exe
```

前置条件：尺子已校准；AFA `AutoBeginPause=1` 且验收热键有效；MAA `resource/` 可由
`REPLICATOR_MAA_RESOURCE` 或父目录发现。读取 `docs/CURRENT_STATE.md` 和 `.agent/PLANS.md`
后再修改；外部 AFA、尺子和游戏只由用户操作。

## 架构与验证

- Rust 2021 workspace；Slint `1.8` 依赖范围（当前锁定 1.17.1）软件渲染；ONNX Runtime 静态链接。
- `repl-core`：作业、投影、状态机；`repl-frames`：尺子 WebSocket；`repl-input`：输入/AFA；
  `repl-vision`：NCC、MAA 兼容战前 OCR 与头像桥接；`repl-capture`：WGC；`repl-app`：UI 与编排。
- 日志写到 exe 旁的 `replicator.log`；probe 必须走 WebSocket，HTTP 已知会被 RST。
- 完成改造后运行 `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo build --release`、`cargo fmt --all -- --check` 和 `git diff --check`。

## 稳定约束

- AFA 负责自动开局暂停、普通暂停/恢复、1 倍速逐帧、暂停技能和暂停撤退；Rust 只负责部署拖拽、
  鼠标定位和单次 AFA 热键触发。`[Hotkeys]/33ms` 是主程序必需项，AFA 配置只读，失败时禁止回退。
- 用户必须先进入关卡并等待 AFA 自动暂停，再点击“开始复刻”；开始预检只接受可信、战斗内、
  带 `frame_id` 的第 0 帧 `1x_paused` 尺子样本。Runner 随后等待用户手动将游戏切回前台和新的
  `frame_id` 样本，不发送开局 `PressPause`，也不自动抢游戏焦点。
- 普通作业在非零可信 `1x_paused` 只能走风险确认式“继续”：截止帧固定且包含边界，前缀动作标为“用户确认
  完成”，新 Session 按作业推导场上状态，最终接管不得越过下一动作帧。继续结果不能计入 M9。
- 操作模块是独立入口。锁定任意可信一倍速暂停帧，焦点后同连接新样本必须仍是起点。保留 +0，不消费待用编队，不计入 M9。见 ADR-0014。
- 作业首动作没有第 60 帧下限；仓库 `sample-job.json` 的 10/40/60 序列可用于精确链路验收。
  开局和巡航仍必须按尺子实际读数闭环，若接管或运行期 Pause 已越过下一动作则安全中止。
- 每个动作派发前的稳定期必须持续读取尺子；最终仅当最新样本仍是目标帧可信 `1x_paused` 才能
  派发，并用该样本记录 `min_frame_id`。确认只接受更大的新样本；任何运行态立即中止，
  `0.2x_paused` 只能等待，最终必须是目标帧可信 `1x_paused`。UI 绝对帧始终显示尺子值。
- `wait_next` 必须传 Machine 当前帧游标；传 0 会错误复用缓存快照。
- AFA 逐帧动作可经历 `1x_running → 1x_paused`；看见 running 后等后续 paused 才结算，未见 running 时
  至少连续两条新 paused 才能结算，单条 paused 可能是旧管线样本。结算前禁止补发 Pause。
  运行期显式 Pause 也必须先确认。
- 运行期 AFA Pause 的无效判定只按派发后的真实 `elapsed` 增长计算，不按分析样本条数；同帧重复
  running 样本不消耗窗口。最多允许增长 6 帧，且 `FRAME_LEAD` 必须仍保留至少 2 帧余量。
- 运行期 AFA Resume 是等待尺子 running 回执的事务；回执前拒绝新的 paused/unknown 积压样本，
  不更新逻辑游标，也不得重发 Resume 或插入其他输入。
- 非最终 Deploy 动作确认后必须再经过 500ms 的目标帧可信 `1x_paused` 稳定窗口，随后才允许同帧
  下一动作或单次 Resume；窗口内出现 running、错帧、非 1x 或离战立即中止。
- `Output`、`Finish` 和最终动作后的收尾都是零输入；`after_last_action` 只兼容解析。
- Rust 直接脉冲（`PauseController`、`GapTuner`、`step-test`、`step-sweep`、`initial_gap_ms`）已删除，不得重新引入；
  逐帧只走 AFA `33ms`，状态机用 `StepStats` 只计数结算结果。旧 `config.json` 里的 `initial_gap_ms` 会被忽略。
- `afa-step-test` 可调用同一 AFA `33ms` 热键做最多 500 次诊断；主复刻与诊断均以尺子证据结算。
- NCC 前先重采样到 1280×720。`heightType` 原始值与 MAA 枚举名相反，禁止按名称修正。
- “扫描编队”只允许截图和本地 OCR，禁止访问 AFA 或输入接口。确认结果是绑定作业/窗口/尺寸且
  30 分钟过期的一次性 Pending，只能由下一次 FromZero 消费；继续、召唤物和装置不得复用。
- F0 必须先恢复 Session/global/profile，再桥接剩余卡片；桥接不唯一、低于阈值、职业冲突或
  margin 不足都回退人工绑定。扫描/确认不落库，只有 F0 桥接或人工绑定事务成功才原子保存。
- 地图装置技能使用 `Skill + location`，显式格子优先于名称，不要求此前 Deploy，也不进入部署栏
  头像绑定；普通干员 Skill 可省略 location，继续按 Session 记录的部署位置定位。
- 编辑页实时尺子绝对帧使用独立 33ms 只读共享快照刷新；“跟随尺子”只控制时间轴光标。不得为了
  降低显示延迟而提高 AFA 探测、游戏窗口扫描或任何输入路径的频率。
- 编辑页资源选择接受 `resource` 或其上一级 MAA 目录；只有地图索引和干员目录均可加载时才原子
  保存 `maa_resource_dir`，并热替换编辑器地图/搜索资源。取消或失败不得覆盖旧配置，也不得产生输入。
- 编辑器时间轴视图起点、缩放由 UI 管理，Rust 只同步光标帧与 `editor-last-frame`，不得再按光标重置视图。
  Window 不写死最小尺寸；窄面板里的 Fluent `LineEdit`/`ComboBox` 必须显式压低 160px 默认最小宽度。
- 界面接线测试用 Slint 测试后端驱动真实 `MainWindow`（按钮、输入、属性），不要写“源码里包含某段文字”
  的断言；`i-slint-backend-testing` 必须与 slint 精确同版本，升级 slint 时同步修改。
- AFC 轴导入/导出只读写用户所选文本文件，不访问 AFC 程序、游戏或 AFA；导出不改变作业保存状态，
  导入结果是未保存草稿，`A2` 这类格子写法不猜，缺失字段交给诊断阻止运行。

## 当前状态

现役快照见 `docs/CURRENT_STATE.md`，执行计划见 `.agent/PLANS.md`，首次安装验收见
`ACCEPTANCE.md`，当前开发构建的验收只按 `docs/REAL_MACHINE_ACCEPTANCE.md`。M8 已于
2026-07-29 通过；用户于 2026-07-30 确认当前 AFA 逐帧构建完成 M9 录像与 CSV 10/10。风险继续不得计入。
战前 OCR/F0 桥接已本地验证，真实画面验收仍以 `docs/REAL_MACHINE_ACCEPTANCE.md` §8 为准。
