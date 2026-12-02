# 焦点系统设计

状态：§2、§7 **已实施**；其余**待定稿**（2026-12-02），§13 的六项还没有确认。进度与待办见 §14。依据 `xui-core/src/focus.rs`、`ui_runtime/focus.rs`、
`event_system.rs`、`overlay.rs`（原 `widgets/overlay.rs`）、`reactive/runtime.rs` 与 `xui-components` 的现状整理。

## 0. 目标

| 目标 | 手段 | 章节 |
|---|---|---|
| 模态层之外键盘到不了 | 陷阱作用域：限制 Tab、`request_focus` 和按键的落点 | §4 |
| 打开浮层焦点进去，关闭后回来 | 作用域记下来处；初始焦点与归还在同一处结算 | §5 |
| Tab 顺序与书写位置一致 | Portal 的内容排在书写它的节点之后 | §6 |
| 浮层里的浮层画在上面 | 嵌套 Portal 默认进入外层的 overlay scope | §7 |
| 焦点所在可见 | 键盘与程序移动焦点后滚动到可见 | §8 |
| 任何地方都能请求焦点 | `FocusHandle::focus()` 走 mailbox；`autofocus` 属性 | §9 |
| 工具栏不抢编辑器的焦点 | `focus_on_press: false` | §10 |
| 组件的停靠点正确 | 修 `Auto` 的判定；列表与树用 roving | §11 |

**不做**：通用的 `FocusScope` 控件（作用域只挂在 Portal 上，§3 解释）；方向键空间导航；跨窗口的焦点；
把 AccessKit 接到原生宿主（`AccessibilityTree` 目前没有生产者，是另一件事）。

## 1. 现状：还差什么

标“实测”的用临时测试验证过，其余由代码得出。

| 问题 | 依据 |
|---|---|
| dialog 打开时，Tab 加空格切换了背景里的 checkbox | 实测；`translator.rs` 的 `ordered_focusables` 从根遍历，不看 modal |
| dialog 打开且无焦点时，背景节点上的快捷键仍会触发 | 实测；`resolve_local_shortcut` 退到根的第一个子节点 |
| **dialog 里的 drop_down 菜单画在 dialog 下面，也点不到** | 实测；两者同在根 scope，z 为 1000 与 2000。modal 的 dialog 截住了命中测试 |
| 打开 dialog / menu / popover / drop_down 后焦点不进去，关闭后不归还 | `OverlayEntry` 不记录焦点 |
| Tab 到滚动区外的项，焦点不可见 | 实测（`tab_scrolls_what_it_focuses_into_view`，ignored） |
| 带 tooltip 的按钮有两个 Tab 停靠点 | 实测；监听 `FocusIn`/`FocusOut` 让容器自己可聚焦 |
| effect 与异步回调里无法请求焦点 | `FocusHandle::request_focus` 需要 `EventContext` |
| 点工具栏按钮会抢走编辑器的焦点 | 按下即聚焦，没有选择退出的办法；`button` 等还在 `on_click` 里再请求一次 |

## 2. 已有的基础（已实施）

第 3 节起的设计建在这些规则上，不改变它们。

- **真源**：每个窗口一个 `FocusManager`。焦点变化都经 `move_focus`，失去焦点另经 `lose`。
- **按键顺序**：控件 raw → Escape 关闭 overlay → 焦点路径上的快捷键 → 默认动作 → 应用级快捷键 → 键盘滚动。
- **结算**：每次派发后 drain 焦点请求，一轮最多 16 次变更。
- **失去焦点**：移除、禁用、隐藏当场清空焦点并留下 `FocusLoss`，下次结算时补发 `Blur`/`FocusOut`。
- **起点**：`FocusStart` 记住 Tab 从哪里继续，跟着移除挪动。
- **窗口激活**：失焦时记 `FocusResume`，切回时恢复；未激活时的程序请求写进 `FocusResume`。

## 3. 作用域

作用域挂在 overlay entry 上，不是新的控件。需要陷阱、归还和逻辑顺序的地方今天都是 Portal；
`OverlayEntry` 已有身份、画序和 modal，再造一棵作用域树只会多一份要同步的状态。
内部以 Portal 的 layer 的 `NodeId` 为键：layer 由运行时建立，与 entry 同生共死，内容的根可空、可多、可换，
都不影响它。没有可见内容的 layer 不算打开（`overlay_layer_shown`），不成为陷阱。将来若需要节点级作用域，不必改动结算逻辑。

```rust
/// What an overlay does with focus while it is mounted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum OverlayFocus {
    /// `Trap` for a modal portal, `Flow` for one that takes input, `Ignore`
    /// for one that does not (`hit_test: false`).
    #[default]
    Auto,
    /// Takes focus when it opens, keeps it inside while it is open, and gives
    /// it back when it closes.
    Trap,
    /// Takes no focus by itself. Tab reaches it after the node it is written
    /// under, and focus inside it goes back there when it closes.
    Flow,
    /// Not in the tab order: a tooltip, a toast.
    Ignore,
}
```

用法：

```rust
portal(
    modal: true,
    focus: OverlayFocus::Trap,      // 省略即 Auto，modal 时同此
    initial_focus: first_field,     // FocusHandle，可选
    restore_focus: opener,          // FocusHandle，可选，默认是打开前的焦点
) { .. }
```

- `PortalSpec` 增加 `focus`、`initial_focus`、`restore_focus`。它们和其他 Portal 选项一样在挂载时取一次。
- `OverlayEntry` 增加 `focus`、`owner: Option<NodeId>`（书写处的宿主节点，今天只有锚定时才经 `AnchorSystem` 间接记录）
  和 `came_from`。`owner` 可能先于 Portal 被删除（`unmount` 先删宿主再删 Portal），读取处过滤一次。
- **不设 `Keep`**（浮层打开但焦点留在触发器上，按 active-descendant 导航）。它要一套“虚拟焦点”，没有使用者；
  带输入框的命令面板把输入框放进浮层即可。

## 4. 陷阱

**当前陷阱**是画序最上面的 `Trap` entry，没有则没有陷阱。它和 `dismissable_overlay`、命中测试的 modal 遮挡同一个次序，
因此“看得见的最上层”“点得到的”“键盘到得了的”是同一层。

可达集 = 陷阱的 layer 子树 + 画在陷阱之上的 `Flow` entry + 它们所拥有的 Portal。陷阱打开期间：

| 操作 | 规则 |
|---|---|
| Tab | 只在可达集内循环，按 §6 排序 |
| `request_focus` 到可达集外 | 不立即生效，改写这个陷阱的 `came_from`：关闭后焦点去那里 |
| `clear_focus`、点空白处 | 焦点清空，`FocusStart::At(layer)`，下一个 Tab 仍从陷阱开头进入 |
| 无焦点时的按键、快捷键、平台命令 | 落到陷阱的 layer，不再落到应用根 |
| 应用级快捷键 | 照常解析，发往 command root。是否在模态下屏蔽是应用的决定 |
| 已在可达集外的焦点 | 不可能：打开陷阱时焦点已移入或清空（§5） |

“请求改写归还处”解决一类常见时序：菜单项的回调先 `request_focus(编辑器)` 再关闭菜单。今天的写法不用改，
焦点在关闭后落到编辑器，而不是先跳出陷阱再被归还覆盖。

## 5. 初始焦点与归还

### 5.1 打开

`mount_overlay` 记一条待办，**不在 commit 里聚焦**：样式与布局未定时 `is_focusable` 没有意义。
下次结算（布局之后）处理：

1. `came_from` = 当前焦点；没有则取待恢复的 `FocusResume`；再没有则为空。
2. 仅 `Trap`：依次取 `initial_focus`、子树里第一个 `autofocus`、第一个可 Tab 到的节点、layer 内第一个
   可程序聚焦的节点（如 dialog 面板）。都没有则清空焦点。

焦点环沿用“最近一次输入是不是键盘”：用键盘打开显示，用鼠标打开不显示。

### 5.2 关闭

entry 卸载时，**只有焦点在它里面，或因它被移除而丢失，才归还**。非模态浮层打开时用户点了别处，焦点已经在别处，
不应被拉回来。归还依次取：

1. `restore_focus`（已绑定且可聚焦）；
2. `came_from`（还在且可聚焦）；
3. `FocusStart::After(owner)`，焦点为空，Tab 从触发器之后继续；
4. 都不在时，没有起点。

嵌套陷阱逐层归还：内层的 `came_from` 在外层之内。外层与内层同一次提交卸载时，内层的归还目标已不存在，
取外层的 `came_from`。

### 5.3 与窗口激活的关系

窗口未激活时打开或关闭浮层，初始焦点和归还都写进 `FocusResume`，不动实际焦点，与程序请求的规则相同。

### 5.4 结算的时机

今天 `settle_focus` 在画完之后，焦点变化晚一帧显示。对“边框复位”无所谓，对“打开 dialog”则会有一帧没有焦点环，
而滚动到可见会多跳一下。改为：

```text
frame:  flush_scroll → rebuild → update_tree
        → settle_focus                ← 打开/归还、失去焦点、mailbox 请求、滚动到可见
        → 若有组件变脏：rebuild → update_tree  （至多一轮）
        → draw
```

至多一轮：结算里的处理器又打开浮层时，其初始焦点留到下一帧。`is_dirty` 要算上未处理的待办和 mailbox 请求，
否则空闲的窗口不会再来一帧。

## 6. 逻辑顺序

Tab 顺序由 DFS 产生，规则改两条：

- 走到节点时，先走它的宿主子节点，再按画序走 `owner` 是它的 Portal。overlayer 本身不再被直接遍历。
- `owner` 已不在或为根的 entry 排在最后，按画序。

正的 `tab_index` 在**各自的作用域内**排序，不再全窗口排序：浮层里的 `tab_index: 1` 不应排到页面最前面。
`Trap` entry 只在自己是当前陷阱时才被遍历；`Ignore` entry 从不遍历。

事件路径不变：Portal 内的 `FocusIn` 沿视觉父链冒泡，到 overlayer 为止，不冒泡到 `owner`。
改成逻辑冒泡会影响 click、快捷键等全部事件，不属于这里。

## 7. 嵌套 Portal 的画序

这是 §4 的前提：陷阱按画序取最上层，而今天 dialog 里的菜单画在 dialog 之下。

Portal 没有显式 `scope` 时，若它写在另一个 Portal 的内容里，就进入**外层 entry 的子 scope**，否则进入根 scope。
子 scope 在第一次需要时建立，z 与外层 entry 相同、画序紧随其后，随外层 entry 移除。`z_index` 因此只在同一层里比较，
dialog（2000）里的 drop_down（1000）画在 dialog 之上，而两个并列的浮层次序不变。

判断“写在哪个 Portal 里”用 `owner` 的祖先链：到达 overlayer 的那个子节点就是外层的 layer。
卸载时内层 Portal 可能后于外层移除（`portals_within` 先列外层），`remove_entry` 对已随 scope 移除的 entry 要能容忍。

`OverlayScopeId` 与 `create_scope` 已存在，没有组件使用；模型不用改，只加“entry 的子 scope”这一个关系。

## 8. 滚动到可见

- **何时**：焦点因 `Keyboard`、`Programmatic`（含初始焦点与归还）改变。`Pointer` 不滚（用户正看着它），`Window` 不滚。
- **怎么滚**：从焦点节点往上，对每个滚动容器取最小位移，使节点落在视口内；节点比视口大时对齐起始边。
  里层先滚，外层按滚动后的位置计算。到 layer 为止，不滚 `owner` 的容器。
- **留白**：默认 8px，让焦点环不贴边；内容到头时由 clamp 收掉。
- **文本控件**：只保证控件本身可见，光标由控件自己的 `ensure_caret_visible` 管。
- **报告**：`Scroll` 事件，来源用已有的 `ScrollSource::Programmatic`，受控的虚拟列表不用改就能跟上。
- **公开**：同一段实现给出 `FocusHandle::scroll_into_view()`，不改变焦点。

虚拟列表没有挂载的行不是节点，Tab 到不了。列表用 roving（§11），由组件先滚动、挂载，再聚焦。

## 9. 从任何地方请求焦点

```rust
impl FocusHandle {
    /// Focuses the bound node once layout is up to date: from an effect, a
    /// timer, the answer to a request. `false` when nothing is bound.
    pub fn focus(&self) -> bool;
}
```

- 与 `ScrollController` 同一个模式：`bind` 时拿到窗口的 `ControllerMailbox`，`focus()` 压入请求并唤醒宿主，结算时取出。
  `NodeId` 在取出处过滤一次。
- `request_focus(cx)` 保留：它在当前事件内生效，`focus()` 在下次结算生效。同一轮里两者都有，后到的赢。
- effect 在挂载之后跑，句柄已绑定，所以 `effect!(|_cx| handle.focus())` 可用；依赖变化时会再次聚焦，
  只想聚焦一次用 `autofocus`。
- `FocusHandle` 是 `Rc`，不跨线程。异步任务在回到 UI 线程的回调里调用。

`focus` 能力增加 `autofocus: bool`：

- 在 `Trap` 浮层里，它是初始焦点的候选（§5.1）。
- 在别处，节点挂载时若窗口没有焦点也没有待恢复的焦点，就聚焦它。**不抢已有的焦点**：
  列表里新插入一行不应打断正在输入的人。

## 10. 按下时不取焦点

`focus` 能力增加 `focus_on_press: bool`，默认 `true`。按下时从命中节点往上找：

- 先遇到 `focus_on_press: false` 的节点，焦点保持不变，既不移动也不清空；
- 先遇到可聚焦节点，聚焦它；
- 都没有，清空。

它不影响 Tab 和程序聚焦，所以工具栏按钮仍可用键盘到达。组件里 `on_click` 中的 `event_cx.request_focus()`
（button、controls、tabs、drop_down、popover、collections，共 16 处）与按下聚焦重复，且会绕过这个属性，一并删除。
`text_input`、`text_surface` 不受影响。

## 11. 组件与停靠点

**`Auto` 的判定**：只有监听 `Focus` 或 `Blur`（`Direct`，只关心自己）才使节点可聚焦；监听 `FocusIn`/`FocusOut`
（冒泡，关心后代）不再算。`tooltip` 的多余停靠点随之消失，`input`、`textarea` 的 `focusable: false` 可以删掉。
**这是行为变化**：只靠 `on_focus_in` 变成可聚焦的节点要显式写 `focusable: true`。仓内没有这样的用法。

| 组件 | 改动 |
|---|---|
| `dialog`、`drawer` | `Trap`；面板 `tab_index: -1`，只作无内容时的落点，不再是一个停靠点 |
| `menu`、`context_menu` | `Trap`，初始焦点为第一个可用项；项为 roving；Tab 关闭菜单 |
| `drop_down` | `Trap`，初始焦点为选中项；方向键在选项间移动，Enter 提交；关闭时的方向键仍直接改值 |
| `popover` | 随 `modal`：模态 `Trap`，否则 `Flow` |
| `tooltip`、`toast` | `Ignore`（由 `hit_test: false` 得出） |
| `command_palette` | 随 dialog；它没有自己的输入框（`query` 由应用给），初始焦点为第一个匹配项 |
| `tree_view` 的节点、`data_table` / `data_grid` 的行 | roving：一组只有一个停靠点，方向键 / Home / End 移动 |

roving 的当前项优先取焦点所在项，其次选中项，再次第一个可用项；当前项被删时取同一位置的项。

## 12. 分期

每期独立可验，带测试，可单独提交审阅。

| 期 | 内容 | 章节 | 依赖 |
|---|---|---|---|
| 3a | 嵌套 Portal 的 scope，`owner` | §7 | — |
| 3b | `OverlayFocus`、陷阱、逻辑顺序 | §3 §4 §6 | 3a |
| 3c | 初始焦点、归还、结算移到画之前 | §5 | 3b |
| 3d | `focus()`、`autofocus`、滚动到可见 | §8 §9 | 3c |
| 3e | `focus_on_press`、`Auto` 判定 | §10 §11 | — |
| 3f | 组件改造与 roving | §11 | 3b–3e |

验收：

- 摘掉三条 ignored：`tab_stays_inside_a_modal_portal`、`the_keyboard_does_not_reach_behind_a_modal_dialog`、
  `tab_scrolls_what_it_focuses_into_view`。
- 新增：dialog 内的 drop_down 点得到、键盘到得了；嵌套陷阱逐层归还；同一提交卸载两层；菜单项先 `request_focus` 再关闭；
  打开者在浮层打开期间被删；窗口未激活时打开与关闭；空闲窗口里 `focus()` 会唤醒一帧。
- `strict-invariants` 全绿；关键规则做变异检查。
- 同步 `docs/components.md`、`overlays.rs` 的模块文档，以及 `CLAUDE.md`、`AGENTS.md` 中
  “modal overlays trap/restore focus”（今天不属实，3c 之后才属实）。

公开 API 的变化：新增 `OverlayFocus`，`portal` 的 `focus`、`initial_focus`、`restore_focus`，`FocusHandle::focus` 与
`scroll_into_view`，属性 `autofocus`、`focus_on_press`。没有删除。行为变化：`modal: true` 的 Portal 默认取走焦点；
`Auto` 的判定；嵌套 Portal 的画序；正 `tab_index` 的作用范围。

## 13. 待定

每项都给了建议，定稿时确认即可。

| # | 问题 | 建议 | 理由 |
|---|---|---|---|
| D1 | `modal: true` 默认即 `Trap`，还是要求显式写 | 默认 | 模态的意思就是外面到不了；不默认的话每个使用者都会漏 |
| D2 | `drop_down` 打开后焦点进菜单，还是留在触发器 | 进菜单 | 与 `menu` 一致；留在触发器要虚拟焦点。代价是打开后方向键不再立即改值，Enter 才提交 |
| D3 | 菜单里按 Tab | 关闭菜单，焦点归还 | 各平台菜单的惯例；循环会让人困在菜单里 |
| D4 | `Auto` 是否不再计入 `FocusIn`/`FocusOut` | 是 | 监听后代不等于自己可聚焦，今天每个使用者都要手动排除 |
| D5 | 模态下是否屏蔽应用级快捷键 | 不屏蔽 | 保存、退出等仍应可用；应用可以在处理器里判断 |
| D6 | 结算移到画之前、至多一轮 | 是 | 打开浮层的那一帧就有焦点；代价是有焦点变化的帧多一次 rebuild 和布局 |

## 14. 进度与待办（2026-12-02）

已实施，都有回归测试（`ui_runtime/tests/focus.rs`、`xui-components/tests/focus.rs`、`xui-components/tests/overlay.rs`）：

- 焦点第 1 步：按键默认动作的次序、派发后结算、变更次数上限。
- 焦点第 2 步：窗口激活、`FocusLoss`、Tab 起点、随帧释放。
- overlay O1：每个 Portal 有运行时自己的 layer；内容可空、可换、可多根；无可见内容的 layer 不算打开。
- overlay O2：Portal 选项随来源更新（`scope`、`on_dismiss` 除外）；overlay 变化后重算 hover。
- overlay O3：嵌套 Portal 的画序（即 3a，§7）；锚定的浮层在 `owner` 不可见或被完全裁掉时隐藏，未锚定的不受影响。
  与 §7 的差别：卸载时内层先于外层，不需要容忍已移除的 entry；`owner` 没有记在 `OverlayEntry` 上，3b 的逻辑顺序要补。
- O2 补：选项变化（如只改 `modal`）若由下一个输入事件 flush，事件前的布局会清掉 work 而不画，
  hover 的结算就没有帧来做。改为 `hover_stale` 计入 `is_dirty`；`update_overlay_entry` 里的 `SYNC_RENDER` 随之删去
  （每次 flush 之后都有 `update_tree`，它无条件重算 `shown_overlays`）。
- overlay O4：按在锚定浮层的锚点（触发器）子树内不算“外部”，非模态 popover 点触发器即关闭。
  用的是锚点而不是 `owner`：未锚定的 Portal 可能写在整页的容器里，那样整页的按下都不会关掉它。模态浮层不受影响，
  触发器被遮挡，按下照常 dismiss。
- overlay P0（整理）：entry 的 `visual_root` 改名为 `layer`（`entry_for_layer`、`layers_in_paint_order`）。
  O4 的触发器记在 `OverlayEntry::trigger` 上，Portal 设置锚点时一并设置（锚定时为锚点，否则为空），
  dismiss 不再读 `AnchorSystem`，anchor 只管放置。`mount_overlay` 建 layer，`unmount_overlay` 连 layer 一起删；
  仍有浮层叠在其中时一并删除它们的 layer 并报告 invariant（以前它们的 layer 会留在树里）。
- overlay O5：`AnchorPlacement::fit_height`（默认开）把内容限高为窗口里的空间：上下两侧取较大者（不翻转时只取首选侧），
  左右侧取窗口高。空间只看锚点与窗口，不看内容，因此不会来回翻转；它随滚动变化，但只在“约束着”内容时
  （内容高度达到旧的或新的上限）才进布局，滚动仍不重新布局。`AnchorPlacement::at(point)` 锚定窗口坐标的点；
  `context_menu` 改用它，去掉 margin 和全窗口的背板（点外部由模态 Portal 的 dismiss 关闭），`menu` 与 `context_menu`
  的面板纵向滚动。Portal 的 `on_place: |cx, placed| ..` 在放置结果（`AnchorPlaced`：翻转后的边、窗口坐标、可用高度）
  变化时被告知，和 size observer 一样在布局里调用、只写信号。

变异检查（2026-12-02）：O1–O3 的 16 条关键规则重跑，15 条被杀；幸存的“零尺寸 `owner` 的 `overlaps` 分支”
原测试的 `owner` 不在裁剪容器里，从未走到它，已改测试。O4、O5 的 12 条规则（锚点内的按下、限高、翻转取较大侧、
上限进布局、点锚定、`on_place` 只在变化时告知、上限只在约束时进布局、每帧重算、`context_menu` 用点）全被杀。

待办：

- overlay P2（退场）：`portal(exit: Duration)`。显示它的条件变假时，书写它的 scope 进入 leaving：主树里的宿主立即删除，
  portal 内容之外的 scope 变为 inert（effect 不再运行、ticker 停止，source 保留给内容读），其中每个 entry 进入 closing
  （照常绘制，但不命中、不模态、不可 dismiss、不可聚焦，锚定冻结在原处）。内容保持响应，`context!(system::portal::Closing)`
  读到 `true`；`exit` 用帧时钟计时（与过渡动画一致），到时卸载。再次显示是另一个 portal，画在关闭中的那个之上；
  外层 scope 卸载时，其中仍在 leaving 的 scope 先被立即卸载。打开了窗口的 scope 不延后。
  组件接入：新增 `effects` 组的样式属性 `opacity`（`ComputedEffectStyle::opacity`，可过渡，不继承、不影响命中）。
  它写进渲染层的合成透明度：小于 1 时节点自成一层，淡出时每帧只重新合成、不重绘；回到 1 时并回父层。
  overlayer 与 portal 的 layer 平时不成层。`dialog`、`drawer` 用 `exit: 150ms`，内容外套 `overlay_fade`
  （读 `Closing`，铺满 layer，`hit_test: false`，opacity 过渡到 0）。锚定的 popover、menu、tooltip 未接入：
  锚定的限高、宽度作用于 layer 的直接子节点，外套一层会改变它们的布局，需要另行处理。
- overlay P3（应用级图层）：portal 的 `scope`（外部拿不到 `OverlayScopeId`）换成 `tier: OverlayTier`。
  `OverlayTier::new(name, z)` 是常量，进入窗口根部按 z 排序的一层，不随书写处嵌套；层内按 portal 的 `z_index` 排。
  `Container` 新增 `hit_test: bool`（默认 true；false 时自身不被命中，子节点照常，如 CSS `pointer-events: none` 只作用于本节点）。
  `toast` 进入 `TOASTS` 层（z 4000），portal 可命中，铺满窗口的定位容器 `hit_test: false`，新增 `action` / `on_action`；
  `z_index` 默认改为 0，只在 toast 之间比较。toast 仍不参与焦点（等焦点 3b 的 Flow）。
- overlay 整理：叠放模型从 `RootOverlayer` widget 的 state 移到 `UiRuntime::overlay_system`（`crate::overlay::OverlaySystem`，
  原 `RootOverlayerState`），与 `AnchorSystem` 并列；模型类型移到 `crate::overlay`，`widgets::` 与 prelude 的导出不变。
  `RootOverlayer` 只剩无 props、无 state 的标记 widget，仍是 root 的最后一个子节点（画序、包含块、继承）。
  portal 的 layer 设 `hit_test: false`，命中测试不再特判 layer 本身。host tree 改为森林（overlayer 不进树）暂不做。
- 顺序（2026-12-02 定）：P2 退场动画（dialog、drawer 已接入，锚定的组件待定）→ P3 应用级图层（已完成），穿插 P4 真实宿主验证；
  焦点 3b–3f（三条 ignored 测试是验收）等 overlay 与 Portal 的设计稳定后再做。
- 另立项：原生弹窗、Portal 内的命令不经过书写处。
- 未在真实窗口与 Windows 上验证 O1–O3 和焦点前两步。
