# UiRuntime 全流程与数据结构手册

以 2026-11-29 当前工作区为基线，系统梳理 `crates/xui-core/src/ui_runtime/` 及其与 `App`、`GuiRuntime`、`reactive::Runtime`、`Columns`、`ControllerMailbox`、`PreparePaint`、`RenderWorld` 的全部数据结构与执行流程。

- [手册 PDF](../../output/pdf/xui-ui-runtime-manual.pdf)：编译产物（27 页，10 章），供直接阅读。
- [Typst 正文](manual.typ)：可编辑手册正文（共 10 章）。
- [手册排版模板](operations-template.typ)：本地 Typst 模板，无第三方在线包依赖。

## 编译生成 PDF

在仓库根目录执行：

```sh
mkdir -p output/pdf
typst compile docs/ui-runtime/manual.typ output/pdf/xui-ui-runtime-manual.pdf
```

默认使用 `PingFang SC`、`Arial`、`Menlo` 字体；在其他操作系统上可在 `operations-template.typ` 中替换为本机已安装的中文字体与等宽字体。

## 章节范围

1. 架构定位与核心心智模型（分层关系、单拓扑 SoA 设计、按调用方拆分的 API 面）
2. 根结构与身份系统（64 位 `NodeId` 标签+代际编码、`HostTree`、存活 ID 前置条件、`UiRuntime` 全字段图鉴）
3. 能力列存储与样式子系统（`CapMask`、`Columns` 26 列、`StyleSystem` 去重池与四层叠加采样模型）
4. 布局、锚点、交互与渲染子系统（`LayoutTree` 热冷分离、8 槽 `LayoutCache`、`AnchorSystem`、`InteractionSystem`、`RenderSystem`）
5. 脏标记与工作调度机制（`HostWorkFlags` 基础位与预设、`UiState` 队列、统一 `PreparePaint` 角色与 `mark_work` 冒泡剪枝）
6. 流程一：响应式提交与树生命周期（`create_node`、`place`、`patch_node`、`update_node`、`remove_subtree`、Overlayer 同步）
7. 流程二：外层帧循环、定时唤醒与三路动画步进（`GuiRuntime` → `App::render`、`ControllerMailbox`、`wake`、可见性门控、动画 Tick）
8. 流程三：`update_tree` 十一步核心管线（从控制器信箱排空、状态/样式/继承、Taffy 排版、锚点、统一 `PreparePaint` 到 `RenderWorld` 同步与呈现确认）
9. 流程四：视觉坐标、命中测试、事件写回、滚动与外部拖放（`visual_layout`、`to_local`、`hit_test`、Overlayer 模态屏障、滚动与拖放目标）
10. 不变量铁律、观测计数器与源码导读索引（`FrameStats`、8 条黄金契约、全部源码文件导读表）
