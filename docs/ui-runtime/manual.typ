#import "operations-template.typ": *
#show: manual

#v(20mm)
#text(size: 11pt, fill: accent, weight: "bold")[XUI · 核心架构与深度学习手册]
#v(8mm)
#text(size: 36pt, weight: "bold")[UiRuntime]
#v(3mm)
#text(size: 24pt, weight: "bold")[全流程与数据结构完全手册]
#v(8mm)
#text(size: 13.5pt, fill: muted)[从响应式提交、能力列、样式继承与动画，到 Taffy 增量布局、锚点、命中测试与 RenderWorld 同步]
#v(12mm)

#note[本手册的实现基线][
  基于 2026-11-29 当前工作区编写，覆盖 `crates/xui-core/src/ui_runtime/` 全部 20 个模块文件，以及其与 `App`、`Windows`、`GuiRuntime`、`reactive::Runtime`、`caps::Columns`、`mailbox::ControllerMailbox`、`widgets::roles::PreparePaint`、`render::RenderWorld` 的完整交互链路。当前架构已由编译期依赖分析的细粒度响应式运行时取代旧 Fiber 树，支持多窗口独立宿主树，并将外部控制器通信与布局后绘制准备统一收敛为 `ControllerMailbox`、`PreparePaint` 角色与 `EnvDeps` 环境依赖索引。
]

#v(8mm)
面向希望完整读懂 `xui` 运行时内核的开发者与维护者。手册先建立“单拓扑真源 + SoA 列式子系统”的全局心智模型，随后逐一拆解所有核心结构体与字段，最后按真实执行时序走通*提交变更、帧调度与动画、十一步 `update_tree` 结算、输入命中与坐标变换*四条完整闭环。

#v(1fr)
#line(length: 100%, stroke: 1pt + accent)
#text(size: 9pt, fill: muted)[本地 Typst 手册模板 · 零外部包依赖 · 对应模块 `crates/xui-core/src/ui_runtime/`]

#pagebreak()
#[
  #show outline.entry: set block(above: 4.5pt, below: 0pt)
  #outline(title: [手册目录与学习路线], indent: 1.2em, depth: 2)
]
#v(8pt)
#note[推荐学习顺序][
  *第一阶段（看懂骨架，第 1–2 章）*：理解 `UiRuntime` 在整个框架里的边界、`NodeId` 64 位编码以及存活 ID 前置条件契约。\
  *第二阶段（看懂状态存储，第 3–5 章）*：掌握 `Columns` 能力列、`StyleSystem` 四层叠加样式、`LayoutTree` 热冷分离缓存、`AnchorSystem`、`InteractionSystem` 以及 `HostWorkFlags` / `PreparePaint` 脏标记冒泡。\
  *第三阶段（走通四大流程，第 6–9 章）*：顺着数据流依次学习 Commit 树变更、外层帧时钟与动画 Tick、`update_tree` 十一步管线、Hit Test 与事件/滚动/拖放写回。\
  *第四阶段（动手调优与排障，第 10 章）*：查阅 `FrameStats` 计数器、8 条维护铁律与核心源码文件的函数级索引。
]

#chapter[
= 架构定位与核心心智模型

== `UiRuntime` 在 `xui` 全局分层中的位置

在当前 `xui` 架构中，整个应用由外到内分为四层职责清晰的运行时对象：

```text
平台宿主 (xui-macos / xui-winit / xui-windows + xui-shell::Shell)
    │  ShellEvent -> RawEvent / RuntimeEvent / PlatformOutput
    ▼
GuiRuntime<B, T>                     [crates/xui-core/src/runtime.rs]
    ├─ TextHost<T>                   全局共享文本整形与段落缓存 (按 NodeId 记账)
    ├─ B: RenderBackend              渲染后端 (xui-vello / xui-skia)
    ├─ SecondaryMap<WindowId, WindowRuntime { FrameClock, PlatformOutput }>
    └─ App                           [crates/xui-core/src/app.rs]
        ├─ reactive::Runtime         全应用唯一：Signal/Memo 依赖图 + 组件作用域实例树
        ├─ TokioRuntime / ThemeHandle / ShortcutManager / PlatformHandle
        └─ Windows                   [crates/xui-core/src/windows.rs]
            └─ SlotMap<WindowId, WindowState>
                ├─ event_translator: EventTranslator
                ├─ size: Size<f32>
                └─ ui: UiRuntime     ★ 每个窗口独占一个 UiRuntime 实例 ★
```

一句话概括 `UiRuntime` 的职责：*它是单个窗口内所有宿主节点（Host Node）及其保留态子系统（能力列、样式、布局、锚点、焦点/输入状态、渲染世界）的跨子系统总拥有者（Cross-subsystem Owner）与帧内结算引擎。*

#table(
  columns: (1.1fr, 1.3fr, 1.8fr),
  [对象], [实例粒度], [核心职责边界],
  [`reactive::Runtime`], [全 `App` 1 个], [管理 `Signal` / `Memo` 依赖图与挂载的组件实例树（`Mounted`），跨窗口共享状态与 Context；变化时直接调用目标窗口 `UiRuntime` 的提交接口],
  [`UiRuntime`], [每窗口 1 个], [持有 `HostTree` 唯一拓扑及全部 `NodeId` 键控子系统；执行状态、样式、Taffy 布局、锚点、`PreparePaint` 绘制前准备、图元重绘、场景同步与命中测试],
  [`RenderWorld`], [每窗口 1 个（位于 `UiRuntime` 内）], [保留态渲染场景，维护节点绘制组、隔离合成层（`IsolatedLayer`）、裁剪链（`ClipNode`）与推式脏区（Damage），产出零拷贝 `FrameView`],
  [`GuiRuntime`], [全运行期 1 个], [持有每窗口 `FrameClock`、共享 `TextHost` 与 `RenderBackend`，编排输入轮询、定时唤醒、帧步进与 `PlatformOutput` 刷新],
)

== 核心哲学：单一拓扑真源 + SoA 列式存储

传统保留模式 GUI 往往同时维护四棵包含父子指针的树：组件树、Widget 树、Layout 树、Render 树，每次增删移节点都要在多棵树之间同步父子列表，既容易失步又浪费内存。

当前 `xui` 在单个窗口内彻底收敛为 *1 棵物理拓扑树 + 多套按 `NodeId` 对齐的列式表（Structure of Arrays, SoA）*：

```text
                  ┌──────────────────────────────────────────────┐
                  │         HostTree<HostData> (唯一拓扑)         │
                  │  parent / first_child / last_child / sibling │
                  └──────────────────────┬───────────────────────┘
                                         │ 共享同一个窗口内稠密 NodeId
       ┌─────────────────┬───────────────┼───────────────┬──────────────────┐
       ▼                 ▼               ▼               ▼                  ▼
  caps::Columns     StyleSystem     LayoutTree     RenderWorld      稀疏特性子系统
 (26 个能力列 +     (StyleNode +   (geometry 56B  (NodeRender +    (AnchorSystem /
  状态层/关键帧)    SharedStyles)   partials 1.1K) Layer/Clip 树)   Interaction / Wake)
```

这一设计同时解决了三个核心工程矛盾：
+ *消除拓扑失步*：`StyleSystem`、`LayoutTree`、`RenderWorld.nodes` 均不保存宿主父子指针；Taffy 排版与 `RenderWorld::prepare_frame` 直接借用 `&HostTree` 遍历父子关系。
+ *CPU Cache 局部性最优*：高频小数据（如 `HostNode` 链表、`LayoutNode` 56 字节几何盒）与低频大数据（如 Taffy `PartialNode` 约 1.1 KB 样式与缓存）分表存放，命中测试遍历数千节点时不会跨过大块冷数据。
+ *按需付费*：大量节点不使用的能力（如 `Transform`、`Scroll`、`Motion`、`Events`、过渡动画）全部放在 `SparseSecondaryMap` 中，未开启的节点占 0 字节。

== 按调用方切分的模块化 API 面

`UiRuntime` 摒弃了早期的巨型单文件设计，在 `crates/xui-core/src/ui_runtime/` 下严格按*“谁来调用”*切分文件与可见性：

#table(
  columns: (1.25fr, 1.05fr, 0.85fr, 1.85fr),
  [模块文件], [唯一调用方], [可见性], [职责范围],
  [`commit.rs`], [`reactive` 提交层], [`pub(crate)`], [*唯一允许修改树形状的入口*：`create_node`、`place`、`update_node`、`patch_node`、`remove_subtree`、Overlayer 与锚点绑定],
  [`query.rs`], [事件系统 / 外部只读], [`pub` (6个) / `pub(crate)`], [树查询、`NodeView` 组装、`visual_layout`、`to_local`、`hit_test`、焦点可及性、光标解析、局部快捷键],
  [`input.rs`], [`event_system`], [`pub(crate)`], [事件分发期间写回 `WidgetState`（hover/active/focus 等）与 `request_update`],
  [`scroll.rs`], [`App` / `event_system`], [`pub(crate)`], [滚动偏移读写、`ControllerMailbox` 滚动队列应用、布局夹紧上报、滚动条几何与命中],
  [`drop.rs`], [`App` / `GuiRuntime`], [`pub(crate)`], [外部拖放目标解析 `drop_target_at` 与向平台发布的 `drop_targets` 可达矩形表],
  [`frame.rs`], [`App` / `GuiRuntime`], [`pub(crate)`], [帧生命周期总控：`begin_frame`、三路动画 `tick_*`、`update_tree`、`prepare_render_frame`、`finish_render_frame`、`is_dirty`],
  [`config.rs`], [`App`], [`pub(crate)`], [宿主环境变更：`set_theme`、`set_scale_factor`、`set_window_visible`、`set_gpu_context`、`set_platform`],
  [`wake.rs`], [`App` / `EventContext`], [`pub(crate)`], [低频定时唤醒注册 `schedule_wake`、最近截止时间 `next_wake`、到期提取 `take_due_wakes`],
  [`work.rs` / `*_pass.rs`], [`UiRuntime` 内部], [`pub(super)` / 私有], [私有四阶段实现：工作标记冒泡（`work`）、样式与继承（`style_pass`）、Taffy 排版（`layout_pass`）、`PreparePaint`/重绘/场景同步（`paint_pass`）],
)

在 `xui-core` 之外，`UiRuntime` 完全是*只读*的，对外仅暴露 6 个方法：`root`、`children`、`parent`、`node`、`contains`、`hit_test`。
]

#chapter[
= 根结构与身份系统（`NodeId`、`HostTree` 与契约）

== `NodeId` 的 64 位窗口内稠密编码

为了支持多窗口共享同一个 `reactive::Runtime`、`TextHost` 与平台异步回复，同时避免大窗口撑爆小窗口的稠密数组，`ui_runtime/host_tree.rs` 自定义了 `NodeAlloc` 分配器，将 `slotmap` 的 64 位 `KeyData` 划分为三段：

```text
 63          54 53                     33 32 31                              0
┌──────────────┬─────────────────────────┬──┬─────────────────────────────────┐
│  窗口标签 tag │     槽位代数 generation  │ 1│        窗口内稠密下标 index       │
│   (10 bits)  │        (21 bits)        │1b│            (32 bits)            │
└──────────────┴─────────────────────────┴──┴─────────────────────────────────┘
 ◄────────────── version (32 bits) ────────► ◄─────── index (32 bits) ───────►
```

#table(
  columns: (1.0fr, 0.9fr, 2.3fr),
  [位段], [容量/范围], [工程语义与安全保证],
  [`index` (低 32 位)], [从 `0` 稠密递增], [每个窗口独立从 `0` 分配并优先复用本窗口 `free` 栈。本窗口所有 `SecondaryMap<NodeId, T>` 的数组长度仅等于*本窗口*峰值节点数（主窗口有 7 万节点时，新建 3 节点子窗口仅占 35 KiB）],
  [`tag` (高 10 位)], [`0 .. 1024`], [由 `Windows::Tags` 轮转分配，最多同时打开 1024 个窗口。通过 `tag_of(node)` 可 `O(1)` 反查节点所属 `WindowId`，无需全局锁或哈希表],
  [`generation` (中 21 位)], [`0 ..= 2_097_151`], [槽位每次 `remove` 时 `+1`；若达到 `MAX_GENERATION` 则该槽位永久退役不再压入 `free`。窗口关闭归还 `tag` 时记录最高代数 `next_floor`，下个复用该 `tag` 的窗口从 `floor` 起跳，彻底杜绝旧窗口悬垂 ID 命中新窗口节点],
  [最低有效位 `1`], [固定为 `1`], [满足 `slotmap::KeyData` 版本号非零奇数约束],
)

#caution[跨窗口容器使用铁律][
  `SecondaryMap` 与 `SparseSecondaryMap` 底层直接用低 32 位 `index` 寻址，不区分高位的 `tag`！因此它们*只能存放同一个窗口的 `NodeId`*；任何跨窗口共享的表（例如 `TextHost::owners`）必须使用 `FxHashMap<NodeId, _>` 比较完整 64 位键值。
]

== 存活 ID 前置条件契约（Live-ID Precondition）

`UiRuntime` 内部消除了防御式的 `Option` 层层判空，确立了严格的*边界过滤契约*：

+ *什么是存活 ID（Live ID）*：当前窗口 `self.hosts.contains_key(id)` 为 `true` 的 `NodeId`。
+ *稠密子系统无条件索引*：每个存活宿主必然在 `HostTree`、`StyleSystem`、`LayoutTree`、`RenderWorld` 中各有一项，内部访问器直接返回 `&T` / `&mut T`（缺失直接 panic 暴露 bug）。
+ *仅在“边界”检查一次*：只有可能跨越节点删除周期留存下来的 ID 才在入口处过滤一次，进入内部流水线后一律视为存活（配合 `debug_assert!`）：

```rust
// frame.rs：所有帧内脏队列排空时统一经 live() 过滤一次，后续函数不再做 contains_key 检查
fn live(&self, mut ids: Vec<NodeId>) -> Vec<NodeId> {
    ids.retain(|id| self.hosts.contains_key(*id));
    ids
}
```

全运行时共有 *7 处边界*：
1. `update_tree` 排空帧内脏队列（`state_change`、`style`、`subtree`、`inheritance`）；
2. 外部控制器信箱与夹紧队列排空（`apply_mailbox_dirty`、`apply_scroll_requests`、`take_clamped_scrolls`）；
3. `set_anchor`（Portal 切换卸载已替换的旧 `visual_root` 时可能传入已删 ID）；
4. `sync_overlayer_children`（提交期 overlay 模型更新与宿主删除分属不同步骤，过滤一次）；
5. 事件分发器处理用户回调返回的 `EventRequest::{Focus, CapturePointer}`；
6. 异步平台回复投递 `Windows::try_window_of(reply.node)`；
7. 对外公开查询 `UiRuntime::contains(id)` 与 `UiRuntime::node(id) -> Option<NodeView<'_>>`。

== `HostTree<HostData>`、`HostNode` 与 `HostData`

`HostTree<D>`（`ui_runtime/host_tree.rs`）由三部分组成：`ids: NodeAlloc`、`nodes: SecondaryMap<NodeId, HostNode>`（双向侵入式兄弟链表）和 `data: SecondaryMap<NodeId, D>`。

#table(
  columns: (1.1fr, 1.25fr, 1.95fr),
  [结构体与字段], [类型], [职责说明],
  [`HostNode.parent`], [`Option<NodeId>`], [父节点 ID；仅 `root`（及尚未 `place` 的新建游离节点）为 `None`],
  [`first_child / last_child`], [`Option<NodeId>`], [首尾子节点指针，支持正向文档序与逆向（Hit Test 从顶到底）`O(1)` 起步遍历],
  [`prev_sibling / next_sibling`], [`Option<NodeId>`], [同级前后兄弟指针，`insert` 与 `detach` 均为纯指针操作 `O(1)`，无需移动 `Vec`],
  [`child_count`], [`usize`], [直接子节点数量，使 `Children<'a>` 实现 `ExactSizeIterator` 与 `DoubleEndedIterator`],
  [`HostData.node_type`], [`WidgetType`], [创建时固定的具象控件枚举标签（`Container`、`Text`、`TextInput`、`Canvas`、`TextSurface` 等）],
  [`reads_raw_events`], [`bool`], [缓存 `widget.reads_raw_events()`，避免原始硬件事件在无监听时遍历祖先链],
  [`prepares_paint`], [`bool`], [缓存 `widget.prepares_paint()`，标识该节点是否实现 `PreparePaint` 角色（样式/尺寸变动时自动派生 `PREPARE_PAINT`）],
  [`key`], [`Option<Key>`], [节点可选声明键],
  [`caps`], [`CapMask`], [64 位能力掩码，标识该控件在 `Columns` 中启用了哪些能力列],
  [`work`], [`HostWorkFlags`], [节点*自身*在本帧待处理的工作位掩码],
  [`subtree_work`], [`HostWorkFlags`], [所有*后代节点*待处理工作位的按位或摘要，用于各阶段 DFS 遍历快速剪枝],
  [`state`], [`WidgetState`], [当前交互伪类位（`HOVERED`、`ACTIVE`、`FOCUSED`、`DISABLED`、`DRAGGING` 等）],
  [`state_before_change`], [`Option<WidgetState>`], [记录本帧首次修改前的状态快照，供样式阶段判断状态规则层是否发生翻转],
  [`widget`], [`WidgetI`], [由 `HostData` 独占的具象控件实例（`Widgets` 枚举），保存控件私有 Props 与内部状态；经宿主树以 `&` / `&mut` 访问],
)

每个 `UiRuntime` 在构造时自带两个*运行时自有常驻节点*（不可被 `remove_subtree` 删除）：
- `root`：树根（`RootWidget`），填充整个窗口视口。
- `root_overlayer`：挂在 `root` 最后一个子节点位置的透明弹层根（`RootOverlayerWidget`）。`place` 在向 `root` 插入任何普通应用节点时，都会强制将其排在 `root_overlayer` 之前，从而保证所有 Portal 弹层永远绘制在普通内容之上、命中测试永远优先于普通内容。

== `UiRuntime` 全 26 个字段总览与 `NodeView`

`UiRuntime`（`ui_runtime/mod.rs`）的所有 26 个字段按职责可分为五组：

#table(
  columns: (1.25fr, 1.35fr, 1.7fr),
  [分组 / 字段名], [类型], [用途],
  [*1. 拓扑与根* \ `hosts` \ `root` / `root_overlayer` \ `node_lifecycle_events`], [`HostTree<HostData>` \ `NodeId` (×2) \ `Vec<NodeLifecycleEvent>`], [唯一节点拓扑与核心宿主数据 \ 窗口根节点与 Portal 弹层容器根 \ 记录 `Created` / `Removed`，供 `App` 通知 `TextHost` 与渲染后端回收缓存],
  [*2. 核心子系统* \ `columns` \ `style_system` \ `layout_tree` \ `anchor_system` \ `interaction_system` \ `ui_state` \ `render_system`], [`caps::Columns` \ `StyleSystem` \ `LayoutTree<WidgetContext>` \ `AnchorSystem` \ `InteractionSystem` \ `UiState` \ `RenderSystem`], [26 个样式与行为能力列 + 状态层 + 关键帧层 \ 目标样式共享池 + 过渡/关键帧动画与继承采样 \ 布局几何 `geometry` 与 Taffy 计算缓存 `partials` \ 稀疏锚点依赖排序与屏幕空间偏移 \ 焦点、指针状态、夹紧记录、解绑观察者与外部拖放 \ 三大帧内脏队列（`layout` / `state_change` / `inheritance`） \ `RenderWorld` 保留场景与 `DamagePolicy`],
  [*3. 环境依赖与续帧索引* \ `env_nodes` \ `nodes_wanting_frame`], [`SparseSecondaryMap<NodeId, EnvDeps>` \ `SparseSecondaryMap<NodeId, HostWorkFlags>`], [声明了窗口环境依赖（`FONT_EPOCH | THEME | SCALE | GPU | SUSPENDABLE`）的存活节点集合，告别按 `WidgetType` 硬编码分表 \ 上一帧 `PreparePaint` 请求继续下一帧推进的存活节点集合，使 `is_dirty` 保持 `O(1)`],
  [*4. 时钟、唤醒与控制器信箱* \ `frame_time` \ `window_visible` \ `drawn_set_moved` \ `mailbox` \ `tickers` \ `wakes`], [`FrameTime` \ `bool` \ `bool` \ `ControllerMailbox` \ `TickerRegistry` \ `SparseSecondaryMap<NodeId, Instant>`], [`begin_frame` 发布的本帧统一时间戳 \ 窗口是否在屏幕可见（唯一控制动画/唤醒是否继续请求新帧的开关） \ 本帧是否有节点显隐或跨父移动，用于唤醒曾因隐藏而挂起的 `SUSPENDABLE` 节点 \ 窗口级统一控制器信箱（合并外部脏节点标记、编程式滚动队列与单一 `wake` 回调） \ `ticker!` 注册的逐帧回调表 \ 节点低频定时唤醒截止时间表（如光标闪烁）],
  [*5. 宿主环境与观测* \ `theme` / `scale_factor` \ `gpu_context` / `platform` \ `text_font_context` \ `raw_event_listeners` \ `stats`], [`Rc<Theme>` / `f32` \ `Option<CanvasGpuContext>` / `PlatformHandle` \ `Option<u64>` \ `usize` \ `FrameStats`], [当前主题与物理像素缩放比 \ 共享 wgpu 设备句柄与平台命令/请求通道 \ 上次 `PreparePaint` 结算时的字体 epoch，变动时统一标脏 `FONT_EPOCH` 节点 \ 监听 `RawEvent` 的存活节点计数（为 `0` 时跳过原始事件冒泡） \ 6 项内部工作量统计计数器],
)

当外部或事件回调查询节点时，`UiRuntime::node_view(id)` 将分散在各列的数据临时拼装成零分配只读视图 *`NodeView<'a>`*：包含 `id`、`node_type`、`key`、`layout`、`previous_layout`、`world_origin`（已叠加滚动与锚点后的实时视觉左上角）、`content_size`、`scroll_offset`、`target_style`、`effective_style` 与 `state`。视图不含控件本身：事件分发要在它旁边可变借用控件，读控件用 `UiRuntime::widget(id)`。
]

#chapter[
= 能力列存储与样式子系统（`Columns` & `StyleSystem`）

== `CapMask` 与 `Columns`：按能力分列的稀疏/稠密存储

在 `crates/xui-core/src/caps.rs` 中，宏 `capabilities!` 统一生成了全框架唯一的 `CapId` 枚举、64 位位集 `CapMask` 以及 `UiRuntime.columns: Columns` 结构体。每个内置或自定义 `#[widget]` 在编译期声明自己选用哪些能力（`style(...)` 与 `behavior(...)`）：未选用的能力在 `Columns` 中*根本没有行*。

=== 17 个样式能力列（Style Capabilities）

样式能力决定节点的 `ComputedStyle`。大多数节点都会用到的 6 个基础能力采用稠密列 `SecondaryMap`，其余 11 个低频或大体积能力采用稀疏列 `SparseSecondaryMap`：

#table(
  columns: (0.95fr, 1.35fr, 1.9fr),
  [存储策略], [包含的样式能力（共 17 项）], [附加层存储],
  [*稠密 (`dense`)* \ 共 6 列], [`BoxSize`（宽高/最小最大尺寸）、`Padding`、`FlexLayout`（方向/对齐/gap/flex）、`Typography`（字体/字号/颜色/行高）、`Background`、`CornerRadius`], [每个样式能力还在 `Columns` 中配有两张*稀疏附加表*：\ 1. `StyleLayers`：`Sparse<SmallVec<[(WidgetStateMatcher, Storage); 1]>>`，存放 `hovered` / `active` / `disabled` 等条件状态层；\ 2. `StyleKeyframes`：`Sparse<(Storage, Storage)>`，存放关键帧动画的 `(From, To)` 补丁。],
  [*稀疏 (`sparse`)* \ 共 11 列], [`Margin`、`Position`（定位与 inset）、`Display`、`Border`、`BoxShadow`、`Clip`、`Visibility`、`Transform`、`Effects`（滤镜与背景模糊）、`Scroll`（滚动方向与滚动条样式）、`Cursor`], [同上。此外 `Background | CornerRadius | Border | BoxShadow` 组成预设掩码 `CapMask::DECORATION`，只有含此掩码的节点才在重绘时生成背景装饰图元。],
)

=== 9 个行为能力列（Behavior Capabilities）

行为能力全部存储在 `SparseSecondaryMap` 中，仅在节点声明时分配；其中 3 个实现了 `CommitCapability`，在写入或卸载行时立即通过 `CommitCx` 触发绑定副作用：

#table(
  columns: (1.25fr, 0.85fr, 2.1fr),
  [行为能力], [提交钩子], [存储内容与运行时消费者],
  [`Focus`], [无], [`FocusProperties`（`Focusability`、`tab_index`），由 `query.rs` 焦点导航读取],
  [`Accessibility`], [无], [`AccessibilityProperties`（角色、名称、`disabled`、`hidden`），影响焦点资格],
  [`Shortcuts`], [无], [节点局部快捷键绑定列表，由 `resolve_local_shortcut` 自焦点向上冒泡匹配],
  [`Motion`], [无], [`transition: Option<Transition>` 与 `animation: Option<Animation>` 时序配置],
  [`Droppable`], [无], [`drop_accepts` 与 `drop_effect`，由 `drop.rs` 外部拖放查询扫描],
  [`Events`], [无], [`EventHandlers`（按 `EventMask` 索引的冒泡/捕获回调闭包表）],
  [`FocusBinding`], [`commit`], [绑定 `FocusHandle` 控制器与节点 ID 的双向关联],
  [`ScrollBinding`], [`commit`], [绑定 `ScrollController` 并挂载窗口级共享 `ControllerMailbox`],
  [`SizeObservation`], [`commit`], [绑定 `size!()` 的 `SizeObserver`；解绑或换绑时记入 `detached_size_observers` 延后通知],
)

== `StyleSystem`：指纹去重共享池与四层叠加采样模型

`StyleSystem`（`ui_runtime/style.rs`）不保存任何树边，只负责两件事：*用最小内存保存每个节点的目标样式*，以及*在过渡动画、关键帧动画和继承采样同时存在时给出正确的当前展示样式*。

=== `StyleNode` 与 `SharedStyles` 去重池

在真实界面中（如 1600 行的列表或数据表），成百上千个节点的最终 `ComputedStyle` 完全相等。因此 `StyleSystem` 没有在每个节点槽位直接内联大体积的 `ComputedStyle`，而是通过 `SharedStyles` 去重：
- `StyleNode` 仅占 *24 字节*：`{ computed: Rc<ComputedStyle>, fingerprint: u64, initialized: bool }`。
- `SharedStyles` 维护 `FxHashMap<u64, SmallVec<[Rc<ComputedStyle>; 1]>>`：先对宽高、gap、字号、边框宽、圆角 6 个高区分度字段做 FxHash 混合算出 `fingerprint`，再经 `PartialEq` 精确比对确认复用同一个 `Rc<ComputedStyle>`。当最后一个持有该样式的节点释放（`Rc::strong_count <= 2`）时自动从池中回收。

=== 四层叠加模型：`computed` → `base` → `effective`

一个节点在同一时刻可能既有目标样式、又受父节点正在播放的颜色/字号动画继承影响、自己还在播放 `Transition` 过渡、甚至叠加了一个循环旋转/闪烁的 `Animation` 关键帧。`StyleSystem` 通过三张稀疏表在目标样式之上按属性逐层覆盖：

```text
  顶层 (最终上屏与布局读取)  ──►  effective(id)
                                    ▲  若有 ActiveKeyframeAnimation：取 keyframes[id].sampled
                                    │  (关键帧未命名的属性透传自下方的 base!)
  中间基底 (过渡与关键帧基准) ──►   base(id)
                                    ▲  1. 若有 ActiveStyleTransition：取 animations[id].sampled
                                    │  2. 否则若有祖先动画继承重采样：取 inherited_samples[id]
                                    │  3. 否则直接回退到 computed(id)
  底层 (静态解析目标)        ──►  computed(id)  (&*nodes[id].computed)
```

#note[为什么必须区分 `computed`、`base` 和 `effective`？][
  1. *子节点的目标继承看 `computed`*：父节点开始一段 300ms 颜色过渡时，其 `effective` 在第 0ms 仍是旧颜色，但子节点的 `computed` 目标必须立即基于父节点的新 `computed` 解析，这样子节点若有自己的 `Transition` 才能在同帧一起启动。\
  2. *关键帧动画浮在过渡之上*：例如一个一直旋转的加载图标（`keyframes` 改 `transform`），鼠标悬停时背景色渐变（`animations` 改 `background`）。因为 `rebase_animation` 是以 `base(id)` 为底叠加上 `From/To` 关键帧补丁，背景色过渡会自然穿透关键帧显示出来，且关键帧结束时过渡不会从关键帧的瞬时值错误回弹。
]
]

#chapter[
= 布局、锚点、交互与渲染子系统

== `LayoutTree<WidgetContext>`：热冷分离与自定义 8 槽缓存

`LayoutTree`（`ui_runtime/layout/mod.rs`）是 XUI 自己持有的 Taffy 低层布局存储。它直接将宿主 `NodeId` 的 64 位 FFI 位无损强转为 `taffy::NodeId`，省去了 Taffy 默认 `TaffyTree` 内部的第二套 `SlotMap` 和映射表，并通过临时适配器 `LayoutView` 直接从 `&HostTree` 读取父子拓扑；Taffy 会按下标循环取子节点，因此每个 `PartialNode` 惰性缓存一份有序 `children`，拓扑每次变化后由 `children_changed` 清空（`HostTree` 仍是唯一真相源）。

=== 热冷双表结构（`geometry` vs `partials`）

#table(
  columns: (1.15fr, 1.35fr, 1.8fr),
  [内部表], [元素类型与单节点体积], [字段与访问频率],
  [`geometry` \ *(高频热表)*], [`SecondaryMap<NodeId, LayoutNode>` \ 约 *56 Bytes*], [`layout: Bounds`（相对父节点的边框盒）、`previous_layout: Bounds`、`world_origin: Point`（不含滚动的文档绝对原点）、`content_size: Size<f32>`、`scroll_offset: Point`。每次鼠标移动 Hit Test、`visual_layout`、`to_local` 均密集连续读取此表。],
  [`partials` \ *(低频冷表)*], [`SecondaryMap<NodeId, PartialNode<WidgetContext>>` \ 约 *1.1 KB*], [`style: tf::Style`、`context: Option<WidgetContext>`（`Text(NodeId)` 或 `Image(Size)`）、`cache: LayoutCache`、`children: OnceCell<Box<[tf::NodeId]>>`、`unrounded_layout: tf::Layout`、`final_layout: tf::Layout`。仅在样式变更写回或 `compute_layout` 运行 Taffy 时访问。],
)

=== 自定义 8 槽环形 `LayoutCache`（`ui_runtime/layout/cache.rs`）

Taffy 自带的默认缓存按“宽高是否已知 + 是否 min-content”分固定槽位，但键里却包含 `parent_size.width`。Flex 容器在同一次布局 pass 中经常用不同的父宽度对同一个子节点发起两次同类型测量（先测固有尺寸，再测行内分配），导致两个结果互相驱逐，退化为每次小改动都重排整棵树。

为此，`xui` 替换实现了 `LayoutCache`：
- *`final_layout: Option<(FinalKey, tf::LayoutOutput)>`*：缓存最终 `PerformLayout` 结果，精确匹配 `(known, available, parent_width, parent_height, axis)`（用 Quiet-NaN payload `0x7fc0_0001..3` 无分支紧凑编码 `None` / `MinContent` / `MaxContent`）。
- *`measurements: [Option<(MeasureKey, tf::Size<f32>)>; 8]`*：为 `ComputeSize` 提供 8 个测量槽位，环形指针 `next: u8` 淘汰最旧项，保证同一帧内多次不同父宽度的探测互不驱逐。
- *向上级联失效短路（`LayoutTree::invalidate`）*：当某节点失效时，清空自身 `cache`，然后沿 `hosts.parent(id)` 向上清空祖先缓存；*一旦遇到某个祖先的 `cache.is_empty()` 立即 `return`*（因为该祖先要么此前已向上失效过，要么是刚插入未排版的节点，要么处于 `display: none` 子树内，其上方不可能持有受影响的旧缓存）。

== `AnchorSystem`：脱离文档流的拓扑序屏幕跟随

`AnchorSystem`（`ui_runtime/anchor.rs`）专为下拉菜单、Tooltip、级联子菜单等“紧贴目标节点屏幕矩形摆放”的场景设计（目前由 `portal(anchor: ...)` 驱动）：

- *核心结构 `Anchor`*：`{ target: Option<NodeId>, placement: AnchorPlacement, offset: Point, width: Option<f32> }`，保存在 `SparseSecondaryMap<NodeId, Anchor>` 中（无锚点时 `offset(id)` 直接 `O(1)` 返回零点，不做哈希查找）。
- *职责正交切分*：
  - 加入锚点集时，`apply_anchored_layout` 将节点的 Taffy 样式设为 `Position::Absolute`、`left: 0, top: 0` 脱离父文档流；
  - *唯一进入布局的部分*：当 `placement.match_width == true` 时，`width` 被设为目标节点的视觉宽度并触发一次增量 Taffy 重排；
  - *完全不进入布局的部分*：最终位置跟随量 `offset` 作为纯屏幕平移量，在渲染侧合成为动态 `transform`，在交互侧由 `visual_layout`、`hit_test`、`to_local` 实时叠加。因此*页面滚动时完全无需重跑布局*，只需每帧更新 `offset` 即可让弹层丝滑紧跟目标！
- *依赖拓扑排序 `placement_order`*：若子菜单 B 锚定在父菜单 A 内部的按钮上，必须先放置 A 再放置 B。`AnchorSystem::visit` 通过 DFS 先递归访问“节点自身的最近锚定祖先”与“目标节点或其最近锚定祖先”，保证一次线性遍历即可解算任意深度的级联锚点链。

== `InteractionSystem` 与 `RenderSystem`

=== `InteractionSystem`（`ui_runtime/interaction.rs`）

集中管理窗口级交互瞬态（节点级回调与属性均已在 `Columns` 中；编程式滚动请求已与外部控件重绘请求合并至 `UiRuntime.mailbox: ControllerMailbox`，共享每窗口唯一的宿主唤醒闭包）：
- `event_state: EventState`：当前 `hovered` 节点、`pointer_capture` 捕获节点、按钮按下与内部拖拽状态。
- `focus: FocusManager`：当前聚焦节点 `focused()` 及焦点变更原因。
- `clamped_scrolls: Vec<AppliedScroll>`：布局收缩导致滚动偏移被夹紧回合法区间时记录的变更（多次连续布局自动合并首尾 `before/after`，归零则抵消丢弃）。
- `detached_size_observers: Vec<SizeObserver>`：提交阶段解绑的尺寸观察者暂存区，延后到布局阶段统一通知，防止在当前提交中途误消通知。
- `external_drag: Option<ExternalDrag>`：当前正悬停在窗口上方的系统外部拖放会话（载荷 `Arc<DragPayload>`、位置与当前命中的 `(NodeId, DropEffect)`）。

=== `RenderSystem`（`ui_runtime/render.rs`）

极简封装 `{ pub world: RenderWorld }`；脏区合并策略 `DamagePolicy` 由后端的 `RenderBackend::damage_policy` 每帧提供，后端可选用 `DamageOptimizer` 在线调整。`RenderWorld` 按宿主 `NodeId` 稠密维护 `NodeRender`（局部原点、动态矩阵、滚动偏移、裁剪形状、隔离层描述符、背景装饰 `decoration`、控件图元组 `groups`、滚动条图元 `scrollbars` 及脏位），并在 `prepare_frame` 时编译出合成层树 `IsolatedLayer`、裁剪树 `ClipNode` 与增量脏矩形区域 `DamageRegion`。
]

#chapter[
= 脏标记体系与工作调度机制（`HostWorkFlags` & `UiState`）

== `HostWorkFlags`：9 个原子工作位与 7 个组合预设

`HostWorkFlags`（`ui_runtime/state.rs`，`u16` 位掩码）是驱动整个 `UiRuntime` 增量流水线的核心语言。每个节点在 `HostData` 上持有 `work`（自身待办）和 `subtree_work`（后代待办并集）。

#table(
  columns: (1.35fr, 0.65fr, 2.2fr),
  [标志位 / 预设名], [位定义], [触发条件与消费阶段],
  [`RECALC_STYLE`], [`1 << 0`], [节点自身样式属性或匹配状态层改变 → 入 `style_dirty_list`，执行 `recompute_node_style`],
  [`RECALC_STYLE_SUBTREE`], [`1 << 1`], [节点换父或全树换主题，继承上下文改变 → 入 `subtree_dirty_list`，递归重算整棵子树目标样式],
  [`RECALC_LAYOUT`], [`1 << 2`], [尺寸/边距/字体度量等布局输入改变 → 立即调用 `layout_tree.invalidate` 清空自身及祖先缓存，入 `layout_dirty_list`],
  [`REBUILD_PAINT`], [`1 << 3`], [尺寸变化、颜色/圆角变化或控件内容改变 → 在 `repaint_dirty_subtree` 中重建 `decoration` 并调用 `widget.render`],
  [`PREPARE_PAINT`], [`1 << 4`], [文本/输入框字形槽待激活，或 `Canvas` / `TextSurface` 内容、有效样式、尺寸、窗口环境变化 → 在布局落定后、重绘前的 `prepare_dirty_paint` 中利用 `subtree_work` 剪枝调用 `widget.prepare_paint`],
  [`SYNC_TREE`], [`1 << 5`], [子节点列表增删重排 → 失效 Taffy 缓存并入 `layout_dirty_list`，且触发场景节点同步],
  [`SYNC_STATE_CHANGE`], [`1 << 6`], [`WidgetState` 伪类位翻转 → 入 `state_change_dirty_list`，检查是否有条件样式层受影响],
  [`SYNC_RENDER`], [`1 << 7`], [布局位置移动、显隐/特效变化、滚动偏移变化 → 在 `sync_host_render_node` 同步原点/裁剪/Layer/滚动条到 `RenderWorld`],
  [`SYNC_TRANSFORM`], [`1 << 8`], [`style.transform`、锚点偏移 `anchor_offset` 或节点尺寸改变 → 在布局确定尺寸后*每帧仅推导一次*动态绘制矩阵],
  [*预设* `CHILDREN_CHANGED`], [`SYNC_TREE | RECALC_LAYOUT`], [父节点的直接子列表发生变化（挂载、移除、移动兄弟顺序）],
  [*预设* `REPARENTED`], [`RECALC_STYLE_SUBTREE | RECALC_LAYOUT`], [节点挂载到新父节点下，或脱离父节点（继承链与布局双双改变）],
  [*预设* `RELAYOUT`], [`RECALC_LAYOUT | REBUILD_PAINT`], [几何度量发生改变，需要重新排版并重绘],
  [*预设* `MOUNT`], [`RECALC_STYLE | RELAYOUT | SYNC_TRANSFORM`], [新节点创建首帧所需的全部初始化工作],
  [*预设* `RESTYLE_TREE`], [`MOUNT | RECALC_STYLE_SUBTREE`], [`set_theme` 切换主题时标在 `root` 上，驱动全树重算样式、布局、重绘与变换],
  [*预设* `SCENE`], [`SYNC_RENDER | SYNC_TREE | REBUILD_PAINT`], [需要向 `RenderWorld` 同步节点空间/裁剪/层/滚动条属性的掩码集合],
  [*预设* `RENDER`], [`SCENE | SYNC_TRANSFORM`], [`sync_render_dirty_subtree` 遍历剪枝所依据的总渲染同步掩码],
)

=== 两条标准脏位翻译桥梁

外部输入从不手拼底层位，而是统一经过两个纯函数转换为 `HostWorkFlags`：
+ *控件属性/事件更新 `HostWorkFlags::from_widget_update(WidgetUpdateFlags)`*：
  - `STYLE_TARGET` → `RECALC_STYLE`；`LAYOUT_INPUT` → `RECALC_LAYOUT`；`PAINT_OUTPUT` → `REBUILD_PAINT`；
  - `TREE` → `SYNC_TREE | MOUNT`；`TEXT_SHAPE` → `PREPARE_PAINT`；`STATE_CHANGE` → `SYNC_STATE_CHANGE`。
+ *计算样式差异 `HostWorkFlags::from_style_diff(StyleDiffFlags)`*：
  - `TEXT | PAINT` → `REBUILD_PAINT`；`LAYOUT | SCROLL` → `RELAYOUT`；
  - `EFFECT | VISIBILITY` → `SYNC_RENDER`；`TRANSFORM` → `SYNC_TRANSFORM`（纯 `transform` 变化绝不触发 `RELAYOUT` 或 `REBUILD_PAINT`！）。

== `UiState` 帧内队列、统一 `PreparePaint` 角色与 `mark_work` 冒泡剪枝

为了避免在样式与状态结算阶段做全树遍历，`UiState`（3 队列）与 `StyleSystem`（2 队列）仅维护 *5 个平铺待办队列*；而布局后的 *`PreparePaint`（文本槽激活 / Canvas 编译 / TextSurface 同步）、图元重绘与场景同步* 全部复用 `HostData.subtree_work` 做剪枝树遍历，既消除了早期的 `shape_dirty_list` / `canvas_dirty_list` 专表，又天然保持父先于子的文档顺序与祖先显隐（`is_drawn`）下传：

#table(
  columns: (1.45fr, 1.15fr, 1.6fr),
  [队列 / 剪枝通道], [入队 / 置位时机], [排空消费时机（均在 `update_tree` 内）],
  [`ui_state.state_change_dirty_list`], [`SYNC_STATE_CHANGE`], [第 2 步：最先排空，可能进一步产生 `RECALC_STYLE`],
  [`style_system.style_dirty_list`], [`RECALC_STYLE`], [第 3 步：单节点目标样式重算],
  [`style_system.subtree_dirty_list`], [`RECALC_STYLE_SUBTREE`], [第 3 步：子树递归目标样式重算],
  [`ui_state.inheritance_sync_list`], [样式重算 / 动画采样移动继承属性], [第 4 步（及 `tick_style_animations` 末尾）：同步采样继承],
  [`ui_state.layout_dirty_list`], [`RECALC_LAYOUT | SYNC_TREE`], [第 6 步：非空则触发 `compute_layout`，排后清空],
  [`subtree_work` 剪枝：`PREPARE_PAINT`], [`TEXT_SHAPE`、`prepares_paint` 节点的样式/尺寸/树变动或 `EnvDeps` 环境切换], [第 9 步：*在样式与布局全部落定后*、重绘之前按树剪枝执行 `prepare_dirty_paint`],
)

=== 统一 `PreparePaint` 角色与光标闪烁零重排不变量（`widgets/roles.rs` & `work.rs`）

所有需要在“布局定下最终尺寸与有效样式之后、生成渲染图元之前”做内部准备的控件（`Text`、`TextInput`、`Canvas`、`TextSurface`）均实现同一个 `PreparePaint` trait，并通过 `EnvDeps` 位标志（`FONT_EPOCH | THEME | SCALE | GPU | SUSPENDABLE`）向运行时声明环境依赖：
- *自动派生规则*：当 `node.prepares_paint` 为真时，`mark_work` 对 `PREPARE_TRIGGERS = RECALC_STYLE | RECALC_LAYOUT | SYNC_TREE` 自动附带 `PREPARE_PAINT`；`mark_style_moved`（继承采样或过渡动画改变有效样式）与 `sync_layout`（边框盒尺寸变化）也会自动附带 `PREPARE_PAINT`。
- *为什么 `PREPARE_TRIGGERS` 刻意排除 `REBUILD_PAINT`？* `TextInput` 与 `TextSurface` 每 500ms 光标闪烁、`Focus`/`Blur` 或 `disabled` 切换时只发出 `PAINT_OUTPUT`（`REBUILD_PAINT`），因为 `PaintContent::paint` 直接读取布尔值 `caret_on` 即可重画前景图元——排除 `REBUILD_PAINT` 保证了光标闪烁绝不会白白触发文本重新整形或 `TextSurface` 状态同步！

=== `mark_work(id, flags)` 的幂等入队与 `O(1)` 均摊冒泡（`ui_runtime/work.rs`）

```text
mark_work(id, flags):
  1. 若 hosts[id].prepares_paint && flags.intersects(PREPARE_TRIGGERS):
       flags |= PREPARE_PAINT
  2. newly_added = flags & !hosts[id].work
     若 newly_added 为空 -> 直接 return! (同一帧重复标脏完全零开销，不会重复入队)
  3. hosts[id].work |= flags
  4. 根据 newly_added 中的位，按需 invalidate Taffy 缓存并压入上述对应队列
  5. 沿 hosts.parent(current) 向上冒泡更新祖先的 subtree_work：
       new_for_parent = remaining & !hosts[parent].subtree_work
       hosts[parent].subtree_work |= remaining
       若 new_for_parent 为空 -> 立即 break! (上方祖先早已包含这些位)
```

在 `update_tree` 第 9 步之前，由于布局阶段的 `sync_layout` 等过程可能新增或移除节点的 `work` 位，运行时先调用 `rebuild_subtree_dirty(root)` 自底向上重算精确的 `subtree_work`，随后依次执行 `prepare_dirty_paint`（内部若产生 `REBUILD_PAINT` 会经 `mark_work` 同步冒泡）、`repaint_dirty_subtree` 与 `sync_render_scene`，最后调用 `clear_work_subtree(root, HostWorkFlags::all())` 将已处理分支的 `work` 和 `subtree_work` 清零。
]

#chapter[
= 流程一：响应式提交与树生命周期（`commit.rs`）

`commit.rs` 是整个运行时中*唯一允许创建、挂载、移动、更新和销毁宿主节点*的入口，由 `reactive::Runtime` 在组件挂载、动态块（`if` / `match` / `for`）分支切换以及信号绑定刷新时调用。

== 宿主节点的一生：五大提交操作详解

=== 1. 创建游离节点：`create_node(draft: Box<dyn ErasedDraft>) -> NodeId`

```text
Draft::mount(id, &mut columns, &mut commit_cx)
   ├─► 1. NodeAlloc::insert() 分配带本窗口 tag 的稠密 NodeId
   ├─► 2. 将静态属性值散列写入 Columns 对应能力列，构造 WidgetI 存入 HostData
   ├─► 3. 若 reads_raw_events 为真，递增 raw_event_listeners 计数
   ├─► 4. 稠密子系统同步建槽：
   │      • style_system.create(id, default_style, initialized = false)
   │      • layout_tree.create(id, tf::Style::default(), taffy_context(id, host))
   │      • render_system.world.create_node(id)
   ├─► 5. 推入 NodeLifecycleEvent::Created(id)
   ├─► 6. 零具象类型分支的统一角色登记与信箱绑定：
   │      • widget.bind_host(id, &mut cx)（HostBinding 角色：Canvas / TextSurface）
   │      • 若 !widget.env_deps().is_empty() -> 插入 env_nodes[id] = deps
   └─► 7. mark_work(id, HostWorkFlags::MOUNT)（若 prepares_paint 为真自动附带 PREPARE_PAINT）
```

注意此时节点处于*未挂接（detached）*状态，`parent == None`，`style_system.initialized(id) == false`。

=== 2. 挂接与移动：`place(parent, child, before)`

无论是首次挂载、列表 `for` 重排（`order_rows`），还是跨父移动，统统只走 `place` 一个函数：
+ *`before` 合法性归一化*：响应式块在寻找“下一个兄弟宿主作为锚点”时，可能会扫到已被 Portal 移到 `root_overlayer` 下的节点；若发现 `before` 的父节点不是 `parent`，自动退化为 `None`（追加到末尾）。
+ *`root_overlayer` 铁律守护*：当 `before` 为 `None` 且 `parent == self.root` 时，自动将 `before` 替换为 `Some(self.root_overlayer)`，确保应用根节点永远排在弹层容器前面。
+ *无变化短路*：若 `old_parent == Some(parent)` 且 `next_sibling == before`，直接返回。
+ *摘除旧位置*：若已有 `old_parent`，执行 `hosts.detach(child)`、`layout_tree.invalidate(old_parent)`、`world.notify_children_changed()`，并对旧父节点标 `CHILDREN_CHANGED`。
+ *插入新位置*：执行 `hosts.insert(parent, child, before)`，失效新父布局，标记 `world.mark_topology_changed(child)`；若更换了父节点（`old_parent != Some(parent)`），设置 `drawn_set_moved = true` 并对 `child` 标 `REPARENTED`，最后对 `parent` 标 `CHILDREN_CHANGED`。

=== 3. 属性更新的两条路径：`patch_node` vs `update_node`

在编译期响应式模板中，动态更新分快慢两条路径写回 `UiRuntime`：
- *细粒度原地补丁 `patch_node(id, patch)`（绝大多数更新走此快路径）*：当 `view!` / `xui!` 中的单个动态属性（如文本内容、`width`、`background`）变化时，`Cx::__patch` 直接定位到具象 `Widgets` 变体与对应的 `Columns` 单列，通过 `HostPatcher` 比较新旧值；值未变则返回空标志，值变了则仅返回该属性对应的 `WidgetUpdateFlags`，其余所有列与 `key` 原封不动。
- *整节点重建 `update_node(id, draft)`（动态 `style` 属性走此路径）*：完整 `Style` 对象横跨多个样式能力列与状态层，无法按单列局部补丁，因此由 `Cx::__rebuild` 重新构建 `HostDraft` 并整体 `scatter` 覆盖该节点的所有行。
- 两条路径最后都会检查：若该节点当前持有焦点但更新后变为 `!is_focusable(id)`（例如按钮变成 `disabled: true`），立即主动撤销焦点（`FocusReason::Disabled`），然后刷新 `taffy_context` 并调用 `request_update(id, flags)`。

=== 4. 子树销毁：`remove_subtree(id)` 与 `drop_node(id)`

销毁必须严格遵循*“先断父链、再自底向上逐个拆除”*的顺序：
+ 先将子树根 `id` 从其父节点 `detach`，失效父节点 Taffy 布局并标 `CHILDREN_CHANGED`。
+ 通过 `self.hosts.subtree(id).collect()` 一次性按前序收集整棵子树，然后 *`.into_iter().rev()` 逆序遍历*（保证调用 `hosts.remove(removed)` 时其 `child_count` 必然为 `0`）。
+ 对每个节点执行 `drop_node(removed)`，严格对称清理创建时登记的全部状态：递减 `raw_event_listeners`、调用 `widget.unbind_host(removed, cx)` 解绑外部句柄、移除 `env_nodes` / `nodes_wanting_frame` / `wakes`、调用 `interaction_system.remove`（清空 hover/capture/focus/clamped_scrolls/drag）、`columns.remove`（触发绑定能力解绑钩子）、`style_system.remove`（归还 `SharedStyles` 引用计数）、`anchor_system.remove`、`layout_tree.forget`、`render_system.world.remove_node`、`hosts.remove`（槽位代数 `+1` 回收），最后推入 `NodeLifecycleEvent::Removed(removed)`。

== Portal 弹层与 `RootOverlayer` 绘制序同步

当组件挂载 `portal(...) { ... }` 块时，其内容宿主并不挂在逻辑父宿主下，而是：
+ 先创建视觉根宿主，调用 `mount_overlay_entry(visual_root, scope, options)` 写入 `RootOverlayerWidget` 内部的栈与 `z_index` 排序模型；
+ 若声明了 `anchor`，调用 `set_anchor(visual_root, Some((target, placement)))` 注册到 `AnchorSystem`；
+ `mount / update / unmount_overlay_entry` 每次都会取出模型计算出的最新 `visual_roots_in_paint_order()`，交给私有函数 `sync_overlayer_children(order)`，将离开的弹层 `detach`（不销毁，由 Portal 自身负责生命周期），并按新的绘制顺序重新挂接到 `root_overlayer` 下。
]

#chapter[
= 流程二：外层帧循环、定时唤醒与三路动画步进

在深入 `UiRuntime::update_tree` 内部之前，必须先看清外层 `GuiRuntime` 与 `App` 是如何驱动一帧的。许多看似微妙的设计（例如光标闪烁为何不耗电、窗口最小化再恢复为何动画不跳帧、编程式滚动为何不闪白帧）全都在这一层解决。

== 一帧的完整外层编排时序（`GuiRuntime::frame_window_at` → `App::render`）

```text
GuiRuntime::frame_window_at(window, now: Instant)
  │
  ├─ 1. app.drain_async_messages()        接收 Tokio 异步 resource! 结果并写入 Signal
  ├─ 2. [若 window_visible]
  │     app.deliver_due_wakes(window, now) 提取到期唤醒并派发 SemanticEvent::Wake
  ├─ 3. 采样窗口专属 FrameClock：
  │     • 可见：frame = clock.tick(now)   推进帧时间并计算本帧 delta
  │     • 隐藏：frame = clock.hold()      冻结时钟 (delta = 0)，仍允许后台完成脏绘制
  ├─ 4. app.begin_frame(window, frame)    发布本帧唯一 FrameTime 到 UiRuntime.frame_time
  ├─ 5. 三路动画步进（均在判断 is_dirty 之前执行，确保新脏位在本帧内结算）：
  │     ├─ app.tick_style_animations(window, frame.delta())
  │     ├─ app.tick_nodes_wanting_frame(window)
  │     └─ app.tick_tickers(window, frame)
  ├─ 6. 检查 app.window_is_dirty(window)：若为真，进入 App::render ──┐
  │     ┌────────────────────────────────────────────────────────────┘
  │     ├─ 6.1 drain_async_messages()
  │     ├─ 6.2 flush_scroll_requests()    先 update_tree -> 应用编程滚动 -> 派发 Scroll
  │     ├─ 6.3 rebuild_sync_if_needed()   reactive.flush + 窗口增删同步 + 应用新主题
  │     ├─ 6.4 flush_node_lifecycle()     排空 Created/Removed 通知 TextHost 与后端
  │     ├─ 6.5 draw_frame()：
  │     │       ├─ ui.update_tree(size, text)           ★ 十一步核心流水线（第 8 章）★
  │     │       ├─ ui.platform().set_drop_targets(...)  基于新布局发布外部拖放可达区域
  │     │       ├─ ui.prepare_render_frame()            RenderWorld 产出 Option<FrameView>
  │     │       ├─ backend.begin_frame / submit / end_frame
  │     │       └─ 若 backend.did_present() -> ui.finish_render_frame() (确认脏区)
  │     ├─ 6.6 dispatch_clamped_scrolls() 派发本帧布局夹紧 Scroll(Layout) 事件
  │     └─ 6.7 assets::collect_released() 回收已卸载控件与旧帧均已释放的资源
  ├─ 7. 若帧后 !app.window_is_dirty(window)：clock.suspend() 挂起时钟等待下次事件
  └─ 8. refresh_platform_output(window)   刷新光标、IME 光标框、窗口标题与菜单输出
```

== 低频定时唤醒机制（`wake.rs`）

连续动画需要每帧（16.6ms / 8.3ms）运行，但像输入框光标每秒闪烁两次（500ms 一次）、Tooltip 延迟弹出这类稀有变化，绝不应该让渲染循环空转：
- 控件在事件处理中通过 `EventContext::request_wake_at(instant)` 调用 `UiRuntime::schedule_wake(node, at)`（每个节点最多保留一个截止时间，存入 `wakes: SparseSecondaryMap<NodeId, Instant>`）。
- 当 `App::is_dirty()` 为 `false`、宿主事件循环准备休眠等待时，查询 `GuiRuntime::next_wake()` 拿到全窗口最早的 `Instant` 设给操作系统定时器。
- 定时器到期触发下一帧，在 `frame_window_at` 最开头由 `take_due_wakes(now)` 弹出所有到期项（*先移除再派发*，方便处理器在回调内直接注册下一次闪烁时间），包装为 `SemanticEvent::Wake` 派发给目标节点。不直接在系统 Timer 回调里跑逻辑，保证了所有状态修改严格遵循单线程帧边界。

== 窗口可见性门控与帧时钟无缝暂停

当窗口被遮挡或隐藏（`set_window_visible(false)`）时，`UiRuntime` 采取了极其精巧的*非对称策略*：
- *不阻止普通数据变更的绘制*：如果后台异步消息改了文字，隐藏窗口依然正常更新，保证用户切回窗口的那一瞬间画面已经是最新内容，且即使平台误报遮挡也绝不会冻死 UI。
- *只切断“为动画/唤醒而主动索要下一帧”*：`is_animating()`（`window_visible && (has_running_style_animations || has_nodes_wanting_frame || tickers.is_running)`）与 `next_wake()` 在不可见时直接返回 `false` / `None`。
- *不抹除动画状态 + 同步冻结 `FrameClock`*：`animations`、`keyframes`、`nodes_wanting_frame`、`wakes` 原封不动保留，同时 `GuiRuntime::set_visible(false)` 调用 `frame_clock.suspend()`。当窗口重新可见时，时钟从暂停处继续计时，所有过渡动画从离开时的精确进度丝滑续播，不会发生时间跳跃。此外，窗口创建时仅通过 `ControllerMailbox::connect_wake` 绑定单一宿主唤醒回调，无论是 `CanvasController::invalidate`、`TextSurfaceHandle` 变更还是 `ScrollController` 请求都经同一条信箱唤醒窗口。

== `tick_style_animations` 的增量采样细节

在每帧开头，`UiRuntime::tick_style_animations(delta)`（`ui_runtime/frame.rs`）对所有正在播放过渡或关键帧的节点执行：
+ 先克隆每个动画节点推进前的 `effective` 样式快照；
+ 调用 `style_system.tick(delta)` 步进所有 `ActiveStyleTransition` 与 `ActiveKeyframeAnimation`（播放完毕的自动从稀疏表移除，回到静态样式零开销状态）；
+ 对每个节点调用 `rebase_keyframes(id, false)`（因为下层 `Transition` 刚刚移动了 `base`，若上层叠着关键帧动画需重算采样），再求推进前后的 `diff = before.diff(after)`；
+ *精细分流*：
  - 若 `diff` 包含继承位（如颜色、字号动画），排队 `mark_inheritance_sync(id, true)`；
  - 调用 `style_change_requires_layout(&before, after)` 检查是否有布局或字体度量字段变化：*若仅为背景色、透明度、圆角或 `transform` 动画，显式移除 `RECALC_LAYOUT`，完全跳过 Taffy 布局阶段*！其中纯 `transform` 动画更只会打上 `SYNC_TRANSFORM`，连 `widget.render` 图元重建都一并跳过！
]

#chapter[
= 流程三：`update_tree` 十一步核心结算流水线

`UiRuntime::update_tree(size, measurer)`（`ui_runtime/frame.rs`）是把所有脏标记转化为确定几何与保留渲染数据的核心引擎。它在两个时机被调用：*每次输入事件分发前*（保证 Hit Test 基于最新布局）和*每次渲染构帧时*。

== 十一步严格偏序全览图

这 11 步的前后顺序由严密的数据依赖决定，任何一步都不能随意调换：

```text
  [1] apply_mailbox_dirty()         排空 ControllerMailbox 异步脏标记 (live 边界过滤失效 ID)
   ▼
  [2] recompute_node_state()        排空 state_change_dirty_list -> 检查状态层翻转
   ▼
  [3] recompute_node_style()        排空 style / subtree 脏队列 -> 目标样式/动画/Taffy 样式
      + recompute_subtree_styles()
   ▼
  [4] sync_pending_inheritance()    目标样式稳定后向下同步采样继承 (未变子节点即剪枝)
   ▼
  [5] 焦点可见性守卫                 若 focused_node 变为 !is_rendered，立即释放焦点
   ▼
  [6] compute_layout() [按需]        run_taffy -> sync_layout -> resolve_anchored_widths
   ▼
  [7] 发布 SizeObservation           通知解绑观察者 + offer 最终边框盒尺寸 (排入下帧)
   ▼
  [8] place_anchored_nodes()        每帧必跑：按拓扑序重算锚点屏幕偏移 -> SYNC_TRANSFORM
   ▼
  [9] rebuild_subtree_dirty()       重算精确子树脏摘要 ->
      -> prepare_dirty_paint()      统一按最终尺寸与有效样式执行 PreparePaint 角色
   ▼
 [10] repaint_dirty_subtree()       重建装饰与调用 widget.render 写入 PaintSink ->
      -> sync_render_scene()        同步空间/裁剪/层/滚动条至 RenderWorld + 一次性推导变换
   ▼
 [11] clear_work_subtree()          清空全部工作位 + publish_all_scroll_metrics()
```

== 关键阶段深度剖析

=== 阶段 2 & 3 & 4：从伪类变化到目标样式、动画启停与继承剪枝（`style_pass.rs`）

- *状态翻转精准过滤（步骤 2）*：鼠标移入移出频繁翻转 `WidgetState::HOVERED`，但绝大多数容器根本没有写 `if hovered { ... }` 样式规则。`recompute_node_state` 对比 `state_before_change` 与当前 `state`，调用 `columns.affects_state_change` 仅检查该节点选用的能力列中是否有 `WidgetStateMatcher` 跨过了匹配边界——*没有状态层受影响时，连 `RECALC_STYLE` 都不会触发*。
- *首次初始化 vs 增量重算（步骤 3）*：
  - 若 `!style_system.initialized(id)`（新建节点首帧）：直接写入 `computed_style`，若有 `animation` 从第 0 帧启动并 `rebase_keyframes`，同步 Taffy 样式后标记 `initialized = true` 返回，绝不会误把“默认初始样式 → 首帧样式”当作一次 `Transition` 过渡播放！
  - 已初始化节点更新时：对比旧 `current_style` 与新 `computed_style`；若配置了 `Transition` 且存在可插值差异（`has_animatable_difference`），以重算前的 `base_before` 为起点启动过渡；若过渡进行中非插值离散属性（如 `clip`）改变，调用 `sync_transition_target` 立即接纳离散值同时保留连续插值进度。
- *采样继承剪枝（步骤 4）*：`sync_children_inheritance` 向下传递父节点的 `effective` 样式时，`StyleSystem::sync_inherited` 先用零克隆闭包 `inherits_differently` 仅比对继承字段；若某子节点自己显式指定了字号/颜色因而未受父节点变化影响，立即返回 `false` 终止该分支向下递归。

=== 阶段 6：三步布局流水线（`layout_pass.rs`）

当 `layout_dirty_list` 非空时，`compute_layout(size, measurer)` 依次执行三小步：
+ *`run_taffy`*：通过 `LayoutView` 运行 `taffy::compute_root_layout` 与 `round_layout`。测量回调 `measure_layout_context` 在测 `Text` 节点时做了重要优化：对于 `MinContent` / `MaxContent` 固有尺寸探测，调用轻量级 `measurer.probe_slot_metrics` 仅算宽高；只有确定宽度的测量才调用 `measure_slot_metrics`，并将内容盒局部 `first_baseline` 加上 `padding.top` 转换为 Taffy 要求的边框盒基线。
+ *`sync_layout`*：自顶向下将 Taffy 结果写回 `LayoutNode`。
  - *CJK 文本防抖动细节*：像素四舍五入后的宽度可能比文本真实浮点整形宽度小 `0.2px`，导致中文段落最后一个字在拖拽缩放窗口时交替换行闪烁！因此 `Text` 与 `TextInput` 专门读取 `unrounded_layout`，其余控件读取像素对齐的 `final_layout`。
  - *脏位派生与滚动夹紧*：位置或尺寸变了标 `SYNC_RENDER`；尺寸变了额外标 `REBUILD_PAINT | SYNC_TRANSFORM`（因为 `transform-origin` 按宽高百分比计算！），若 `node.prepares_paint` 为真同时标 `PREPARE_PAINT`。写完子节点后汇总 `content_size`，若容器可滚动则执行 `clamp_scroll_offset`，发生夹紧则记入 `record_clamped_scroll`。
+ *`resolve_anchored_widths`*：按 `AnchorSystem::placement_order` 遍历开启了 `match_width` 的锚定节点，将其 Taffy 宽度设为目标节点的 `visual_layout(target).width()` 并做增量重排。

=== 阶段 9 & 10：统一 `PreparePaint` 准备、重绘与“一帧一次”变换合成（`paint_pass.rs`）

- *为什么 `Text`、`TextInput`、`Canvas` 与 `TextSurface` 统一在步骤 9 准备？*
  - 早期设计中，`TextInput` 在样式前预整形（会读到尚未结算的旧样式）、`Text` 在布局尾声扫表激活字形槽、`Canvas` 与 `TextSurface` 又走另一套 `canvas_dirty_list`。现在四者在样式与最终边框盒尺寸全部落定后，由 `prepare_dirty_paint` 统一按 `subtree_work` 剪枝树遍历调用 `widget.prepare_paint(PreparePaintCx)`。
  - 若 `measurer.font_epoch()` 变化，先对 `EnvDeps::FONT_EPOCH` 节点标 `PREPARE_PAINT`；若 `drawn_set_moved` 为真，唤醒曾因隐藏挂起且当前重新可见的 `EnvDeps::SUSPENDABLE` 节点。
  - 遍历中父节点的 `is_drawn` 向下传递：若某 `SUSPENDABLE` 节点不可见，直接调用 `suspend_paint()` 并移出 `nodes_wanting_frame`；否则根据返回的 `PrepareOutcome` 更新 `nodes_wanting_frame`、记录 `clamped_scroll` 并按需打上 `REBUILD_PAINT`。
- *`repaint_dirty_subtree`*：对带 `REBUILD_PAINT` 的节点，若 `caps` 含 `DECORATION` 则生成背景/边框/阴影 `ShapePrimitive`，再调用 `widget.render(id, rect, &style, &mut sink)` 收集前景图元组写入 `RenderWorld`。
- *`sync_render_dirty_subtree` 的双通道独立同步*：
  - 若节点含 `HostWorkFlags::SCENE`：调用 `sync_host_render_node` 向 `RenderWorld` 推送 `local_origin`、`visible`、`clip_shape`（含圆角裁剪或滚动容器自动裁剪）、`layer_descriptor`（由滤镜/背景模糊自动判定是否隔离离屏层）、`scroll_offset` 与 `scrollbars` 图元。
  - 若节点含 `HostWorkFlags::SYNC_TRANSFORM`：调用 `sync_effective_transform` *利用已落定的最终尺寸，每帧至多计算一次* `style.transform.to_affine(size).then(Affine::translate(anchor_offset))` 并写入 `RenderWorld::set_dynamic_transform`——若节点只改了 `transform` 或锚点跟随移动，根本不会进入 `SCENE` 或 `repaint`！

== 呈现确认闭环：`prepare_render_frame` 与 `finish_render_frame`

`update_tree` 完成后，`App::draw_frame` 调用 `ui.prepare_render_frame()`：若自上一帧确认以来没有任何场景变动与未确认脏区，返回 `Ok(None)` 跳过后端提交；否则返回零拷贝 `FrameView<'_>` 交给后端绘制。*只有当 `backend.did_present()` 返回 `true` 时*，才调用 `ui.finish_render_frame()` 执行 `world.acknowledge_frame()` 清空本帧已消费的层脏矩形——若后端因表面丢失等原因未能呈现，脏区自动保留到下一帧补画，绝不丢画。
]

#chapter[
= 流程四：视觉坐标、命中测试、事件写回与滚动/拖放

== 保留几何 vs 实时视觉几何（`visual_layout` & `to_local`）

`LayoutNode.world_origin` 刻意*不包含*任何祖先的 `scroll_offset` 或 `anchor_offset`——这样容器滚动或弹层锚点移动时，成千上万个子孙节点完全不需要重写 `LayoutNode`！实时屏幕坐标在查询时沿祖先链动态合成（树深通常在十余层以内，纯稠密数组寻址仅耗时纳秒级）：

```text
节点 id 在窗口逻辑坐标系中的左上角 (visual_layout):
  visual_origin = layout_node.world_origin
                  - ( Σ 所有可滚动祖先的 scroll_offset )
                  + ( 自身 anchor_offset + Σ 所有祖先的 anchor_offset )

窗口坐标 viewport_pos 转节点 id 边框盒局部坐标 (to_local，自下而上迭代):
  local = viewport_pos
  从 current = id 向上循环：
    local -= layout_tree.node(current).layout.origin()
    若无 parent -> 返回 local
    local = local - anchor_offset(current) + layout_tree.node(parent).scroll_offset
    current = parent
```

== 命中测试与 `RootOverlayer` 模态栈屏障（`query.rs`）

`UiRuntime::hit_test(point)` 从 `self.root` 出发递归执行 `hit_test_from`，返回三态枚举 `HitTestOutcome::{Miss, Hit(NodeId), Blocked}`：

+ *显隐一票否决*：若 `!is_drawn(effective_style)`（`visibility != Visible` 或 `display != Visible`），整棵子树立即返回 `Miss`。
+ *裁剪与圆角几何判定*：若节点开启了 `paint.clip` 或本身是可滚动容器，先用 `hit_test_clip_contains(visual_layout, border_radius, point)` 检查点是否落在矩形及四个圆角扇区内；在裁剪区外则直接剪掉整棵子树返回 `Miss`。
+ *逆文档序深度优先*：通过 `self.hosts.children(id).rev()` *从最后一个子节点往前测*（因为文档序靠后的兄弟绘制在上方）；一旦某子树返回 `Hit` 或 `Blocked` 立即短路返回，所有孩子都 `Miss` 时再检查自身 `contains_point`。
+ *`RootOverlayer` 的特殊栈规则（`hit_test_root_overlayer`）*：
  - `root` 的最后一个孩子是 `root_overlayer`，因此命中测试*最先进入弹层栈*，从最顶层弹层往下测：
  - 若弹层配置 `hit_test == true`（默认）且命中其内部节点，直接返回 `Hit(id)`；若 `hit_test == false`（如纯展示穿透浮层），跳过其子树；
  - *模态屏障（Modal Barrier）*：若某弹层配置 `modal == true`，即使点击落在其视觉框之外，也会立即返回 `HitTestOutcome::Blocked`（顶层 `hit_test` 将 `Blocked` 转为 `None`），从而彻底阻断点击穿透到下层弹层或底层页面内容！
  - 透明的 `root_overlayer` 自身永远返回 `Miss`，绝不拦截正常事件。

此外，`dismissable_overlay()` 与 `overlay_contains_pointer()` 共同支撑“点击外部关闭菜单/弹窗”：悬停在菜单之上的 Tooltip 绘制序高于菜单，点击 Tooltip 不会被误判为点击了菜单外部。

== 事件分发前置结算、状态写回与键盘三级回退

=== 为什么 `App::dispatch_event` 在分发前必须先跑 `update_tree`？

看 `app.rs` 的 `dispatch_event` 顺序：`rebuild_sync_if_needed()` → `ui.update_tree(size, text)` → `dispatch_clamped_scrolls()` → `ui.dispatch_event(...)`。如果上一条事件或异步回调刚挂载了一个新按钮或移动了布局，下一条紧跟着到达的鼠标点击如果直接测旧 `LayoutNode`，就会点空或点错目标。前置结算保证了每一次事件命中看到的永远是最新一致的几何树。

=== 事件系统的写回通道（`input.rs`）

事件分发器通过 `event_path(target)`（返回栈上内联的 `SmallVec<[NodeId; 16]>`，从 `root` 到 `target`，常规树深零堆分配）执行捕获与冒泡，并通过两个写回接口修改 `UiRuntime`：
- `set_widget_state_flag(id, flag, enabled)`：更新 `HostData.state`，用 `get_or_insert(before)` 保留本帧首次修改前的原始状态，并标 `SYNC_STATE_CHANGE`。
- `request_update(id, WidgetUpdateFlags)`：控件内部状态改变（如 `TextInput` 光标移动或文字插入）时请求对应重绘/重测/重排。

=== 键盘事件的三级责任链（`GuiRuntime::handle_window_event`）

当收到未消费的键盘事件 `RawKeyboard` 时，运行时严格按优先级依次尝试：
+ *第 1 级（控件语义事件）*：派发给当前焦点节点并沿祖先冒泡；
+ *第 2 级（快捷键命令）*：若未消费，调用 `App::resolve_shortcut`——先由 `UiRuntime::resolve_local_shortcut` 从焦点节点向上查 `Shortcuts` 能力列，未命中再查 `App::shortcuts` 全局表（目标定为 `command_root`），命中后派发 `SemanticEvent::Command`；
+ *第 3 级（默认导航滚动）*：若仍未消费，调用 `App::dispatch_keyboard_scroll` 处理方向键、`PageUp/Down`、`Home/End`、`Space` 默认容器滚动。放到最后一级保证了聚焦在 Tab 栏或输入框里按左右/Home 键绝不会误滚外层页面。

== 滚动闭环与外部拖放目标发布（`scroll.rs` & `drop.rs`）

=== 三种滚动来源与单源滚动条几何

- *三种 `ScrollSource`*：① 用户滚轮/拖动滚动条/键盘导航；② `ScrollController` 编程式请求（在 `App::render` 开头由 `flush_scroll_requests` 先跑一遍 `update_tree` 拿到最新 `content_size` 后再执行 `apply_scroll_requests` 并同步触发回调，使虚拟列表在同一帧挂载新行、不闪空白）；③ 布局内容收缩夹紧（`ScrollSource::Layout`）。
- *单源滚动条几何 `scrollbar_parts`*：绘制侧生成滚动条 `ShapePrimitive` 与交互侧 `scrollbar_hit(point)` 拖拽命中调用的是*同一个纯几何函数*，永不错位；且 `scrollbar_hit` 从外层祖先向内查找（`event_path` 正序），因为父容器的滚动条绘制在所有子内容（含嵌套子滚动容器）之上。
- *`TextSurface` 特例*：代码编辑器表面自己管理虚拟化行度量与像素滚动，因此 `set_scroll_offset`、`scroll_metrics` 与 `node_scrollbar_parts` 均针对 `WidgetType::TextSurface` 走其内部状态分支并标 `PREPARE_PAINT`。

=== 外部系统拖放（`drop.rs`）与 `PlatformOutput`

- *实时命中 `drop_target_at(point, kinds)`*：先 `hit_test(point)`，再沿祖先向上找*最内层*声明了非空 `Droppable` 的节点。若该内层节点不接受当前拖放类型（`!accepts.admits(kinds)` 或 `DropEffect::None`），直接判定为无目标拒绝投放，*绝不穿透给外层祖先投放区*。
- *静态表面发布 `drop_targets()`*：每帧绘制后扫描稀疏的 `Droppable` 列，剔除被模态层阻挡、处于不可交互弹层或隐藏子树内的节点，按祖先裁剪盒求交集并按文档绘制序排序生成 `Vec<DropTarget>` 写入 `PlatformHandle`，供宿主窗口在 OS 拖放掠过时即时应答光标效果。
- *光标样式拉取式解析 `resolved_cursor()`*：每轮事件/帧结束在 `refresh_platform_output` 中拉取一次——若存在 `pointer_capture_node`（例如正在拖拽选中文本移出了输入框边界）则优先从捕获节点向上查找第一个声明了 `cursor` 样式的祖先，否则从 `hovered_node` 向上查找，彻底避免了推式追踪各种状态组合导致的漏刷光标问题。
]

#chapter[
= 不变量铁律、观测计数器与源码导读索引

== `FrameStats`：六项核心工作量观测计数器

`UiRuntime.stats: FrameStats`（`ui_runtime/mod.rs`）内置了 6 个精确计数器，单测与基准测试直接断言它们来防止增量管线退化（防止不该重算的节点被意外扫到）：

#table(
  columns: (1.35fr, 1.05fr, 1.8fr),
  [字段名], [清零/累计周期], [精确统计口径与性能断言用途],
  [`update_visits`], [每次 `update_tree` 清零], [本轮状态检查（`recompute_node_state`）与目标样式重算（`recompute_node_style`）访问的节点总次数。修改单个兄弟时应为常数级而非 `O(N)`。],
  [`inheritance_visits`], [`update_tree` 或 `tick_style_animations` 清零], [本轮采样继承重解析（`sync_inheritance_against`）访问的子节点数。验证非继承属性变化时为 `0`，继承属性被子节点显式覆盖后立刻截断。],
  [`layout_passes`], [运行期单调累加], [`run_taffy` 实际调用的次数。验证纯颜色/透明度/`transform`/纯滚动帧不增加此计数；`match_width` 锚点宽度变化时会额外 `+1`。],
  [`repaint_passes`], [运行期单调累加], [`repaint(id)` 重建装饰并调用 `widget.render` 的节点总次数。验证位置平移、滚动、纯 `transform` 动画不触发控件重绘。],
  [`transform_syncs`], [运行期单调累加], [`sync_effective_transform` 执行总次数。验证同一帧内 `style.transform`、锚点与尺寸同时变化时，每个节点至多计算 *1 次*，且使用的是布局后的最终尺寸。],
  [`host_updates`], [运行期单调累加], [`update_node` 与 `patch_node` 被响应式提交调用的总次数。验证未变绑定由于编译期订阅隔离与属性 `PartialEq` 短路不会打扰宿主。],
)

常用验证命令（在仓库根目录运行）：

```sh
# 运行 xui-core 全部单元与集成测试
cargo test -p xui-core

# 开启严格不变量模式（所有跨子系统一致性 invariant! 直接升级为 panic）
cargo test -p xui-core --features strict-invariants

# 运行真实分配器统计的内存与单帧耗时剖析基准
cargo test -p xui-core --release --test memory -- --ignored --nocapture
```

== 维护与扩展 `UiRuntime` 的 8 条黄金契约

在修改或为 `UiRuntime` 添加新特性时，请逐条核对以下不变量：

+ *树结构修改单门原则*：只有 `commit.rs` 中的 `create_node`、`place`、`remove_subtree` 与 `sync_overlayer_children` 可以修改 `HostTree` 拓扑；其他任何阶段严禁直接调用 `hosts.insert / detach / remove`。
+ *存活 ID 边界过滤原则*：内部函数一律以“传入 `NodeId` 存活”为前置条件，不要在内部到处塞 `if !self.hosts.contains_key(id) { return; }` 掩盖调用方 bug；异步或跨阶段队列必须在排空入口用 `live()` 过滤一次。
+ *稠密子系统生命周期严格对齐*：`HostTree`、`StyleSystem`、`LayoutTree`、`RenderWorld` 的节点槽位必须在 `create_node` 中同步创建、在 `drop_node` 中按子先于父顺序同步销毁，任何一方遗漏都会在下次索引或复用槽位时 panic。
+ *单窗口表禁止混入跨窗口 `NodeId`*：所有 `SecondaryMap` 与 `SparseSecondaryMap` 仅用低 32 位下标寻址，绝不能把窗口 A 的 `NodeId` 写入窗口 B 的 `UiRuntime` 表中。
+ *绘制变换（Paint Transform）禁止当场直写*：任何修改 `style.transform`、`anchor_offset` 或节点尺寸的代码，只允许标 `HostWorkFlags::SYNC_TRANSFORM`，由 `sync_render_dirty_subtree` 在布局确定尺寸后统一派生一次。
+ *`root_overlayer` 尾置不变量*：`root` 的最后一个子节点永远是 `root_overlayer`，普通宿主必须挂在它前面，保证绘制最顶层与 Hit Test 最优先。
+ *`window_visible` 仅门控主动帧请求*：不可见窗口停止 `is_animating` 与 `next_wake` 并挂起 `FrameClock`，但不得丢弃待处理的数据脏位或清空正在进行的动画记录。
+ *呈现确认（Acknowledge）后置原则*：`finish_render_frame` 只能在 `backend.did_present() == true` 之后调用，防止未上屏的帧提前清空 `RenderWorld` 脏矩形导致画面残缺。

== `ui_runtime` 及关联模块源码导读索引

#table(
  columns: (1.65fr, 2.35fr),
  [源码路径（相对仓库根）], [核心结构体与关键函数导读目标],
  [`crates/xui-core/src/ui_runtime/mod.rs`], [`UiRuntime` 26 字段总定义、`FrameStats`、`NodeView`、`Drop` 解绑观察者],
  [`crates/xui-core/src/ui_runtime/host_tree.rs`], [`NodeAlloc` 64位编码、`HostTree`、`HostNode` 双向链表、`HostData`（含 `prepares_paint`）、`Children`/`Ancestors`/`Dfs`],
  [`crates/xui-core/src/ui_runtime/state.rs`], [`HostWorkFlags`（含 `PREPARE_PAINT` 等 9 原子位 + 7 预设）、`from_widget_update`、`from_style_diff`、`UiState` 3 队列],
  [`crates/xui-core/src/ui_runtime/work.rs`], [`mark_work` 幂等入队与冒泡剪枝、`mark_style_moved`、`mark_env_dirty`、`rebuild_subtree_dirty`、`clear_work_subtree`],
  [`crates/xui-core/src/ui_runtime/commit.rs`], [`with_node_ids`、`create_node`（`bind_host`/`env_deps`）、`place`、`update_node`、`patch_node`、`remove_subtree`、Overlayer],
  [`crates/xui-core/src/ui_runtime/style.rs`], [`StyleSystem`、`StyleNode`、`SharedStyles` 指纹池、`ActiveStyleTransition`、`ActiveKeyframeAnimation`],
  [`crates/xui-core/src/ui_runtime/style_pass.rs`], [`recompute_node_state`、`recompute_node_style`、`sync_pending_inheritance`、`rebase_keyframes`、`sync_effective_taffy_style`],
  [`crates/xui-core/src/ui_runtime/layout/mod.rs`], [`LayoutTree`（`geometry` + `partials`）、`LayoutNode`、`LayoutView`、`invalidate` 级联短路],
  [`crates/xui-core/src/ui_runtime/layout/cache.rs`], [`LayoutCache` 8 槽测量缓存、`MeasureKey` / `FinalKey` NaN 编码],
  [`crates/xui-core/src/ui_runtime/layout_pass.rs`], [`compute_layout`、`run_taffy`、`measure_layout_context`、`sync_layout`、`resolve_anchored_widths`],
  [`crates/xui-core/src/ui_runtime/paint_pass.rs`], [`prepare_dirty_paint`、`prepare_node_paint`、`repaint_dirty_subtree`、`sync_render_scene`、`sync_effective_transform`],
  [`crates/xui-core/src/ui_runtime/frame.rs`], [`begin_frame`、`tick_style_animations`、`tick_nodes_wanting_frame`、`tick_tickers`、`update_tree`、`prepare/finish_render_frame`、`is_dirty`],
  [`crates/xui-core/src/ui_runtime/query.rs`], [`node`、`visual_layout`、`to_local`、`hit_test_from`、`hit_test_root_overlayer`、`is_focusable`、`resolved_cursor`],
  [`crates/xui-core/src/ui_runtime/input.rs`], [`set_widget_state_flag`、`request_update`、`dispatch_event`],
  [`crates/xui-core/src/ui_runtime/scroll.rs`], [`set_scroll_offset`、`scroll_metrics`、`apply_mailbox_dirty`、`apply_scroll_requests`、`scrollbar_parts`、`scrollbar_hit`],
  [`crates/xui-core/src/ui_runtime/anchor.rs`], [`Anchor`、`AnchorSystem`、`placement_order` 依赖拓扑排序],
  [`crates/xui-core/src/ui_runtime/interaction.rs`], [`InteractionSystem`、`CommitCx`（携带 `&ControllerMailbox`）、`record_clamped_scroll`],
  [`crates/xui-core/src/ui_runtime/drop.rs`], [`ExternalDrag`、`drop_target_at`、`drop_targets` 可达裁剪矩形计算],
  [`crates/xui-core/src/ui_runtime/wake.rs`], [`schedule_wake`、`cancel_wake`、`next_wake`、`take_due_wakes`],
  [`crates/xui-core/src/ui_runtime/config.rs`], [`set_theme`、`set_scale_factor`、`set_window_visible`、`set_gpu_context`、`set_platform`（基于 `EnvDeps` 标脏）],
  [`crates/xui-core/src/mailbox.rs`], [`ControllerMailbox`（统一 `dirty` + `scrolls` + 单一 `wake`）与 `MailboxBindings`],
  [`crates/xui-core/src/widgets/roles.rs`], [`PreparePaint`、`HostBinding`、`PreparePaintCx`、`PrepareOutcome`、`EnvDeps`、`PaintContent` 等控件角色契约],
  [`crates/xui-core/src/caps.rs`], [`capabilities!` 注册表、17 样式列 + 9 行为列、`Columns`、`compute_style`、`keyframe_styles`],
  [`crates/xui-core/src/render/world.rs`], [`RenderWorld`、`NodeRender`、`IsolatedLayer`、`ClipNode`、`PaintSink`、`prepare_frame`],
  [`crates/xui-core/src/app.rs` & `windows.rs`], [`App::render`、`App::dispatch_event`、`Windows` 多窗口标签分配与生命周期同步],
  [`crates/xui-core/src/runtime.rs`], [`GuiRuntime::frame_window_at`、`handle_window_event`、`FrameClock` 与 `PlatformOutput` 同步],
)
]
