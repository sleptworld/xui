//! Mounting (binding), flushing, and the host tree it writes into.
//!
//! A scope's template nodes are hosts, child components and blocks. Hosts
//! are created in [`UiRuntime`] and placed under their parent host; a child
//! component's or a block's rows' hosts are placed directly under the host
//! the component or block stands in, before the next host that follows it.
//! There is no fragment host: a block is only a position.
use std::any::Any;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::rc::Rc;

use slotmap::SlotMap;
use xui_interface::{NodeId, WidgetUpdateFlags, WindowId};

use super::block::{BlockCx, BlockState, Row, RowParts};
use super::graph::{EffectId, Graph, InstanceId, Notifier, SourceId};
use super::host::{HostPatcher, PatchScope};
use super::props::{Component, Derived, PropCx};
use super::signal::{ContextKey, Signal};
use super::template::{
    ChildSpec, ComponentDef, Context, EffectSpec, HostDraft, Lane, MountCx, NodeKind, PendingMount,
    Run, Scope, StaticNode,
};
use crate::node::Draft;
use crate::property::{IntoProp, Property, PropertyMarker};
use crate::ui_runtime::UiRuntime;
use crate::widgets::WidgetVariant;
use crate::windows::Windows;

/// What a running effect or handler gets. Writes go through it: only code
/// given a `Cx` can set a signal.
pub struct Cx<'a> {
    notifier: &'a Notifier,
    /// The hosts of the scope a binding runs in; `None` for handlers and
    /// `effect!`s, which write no host.
    host: Option<HostCx<'a>>,
}

struct HostCx<'a> {
    ui: &'a mut UiRuntime,
    hosts: &'a [Option<NodeId>],
    portals: &'a [MountedPortal],
    instance: &'a Rc<dyn AnyInstance>,
}

impl<'a> Cx<'a> {
    /// The `Cx` of a handler: writes, and nothing else.
    pub(crate) fn handler(notifier: &'a Notifier) -> Self {
        Self {
            notifier,
            host: None,
        }
    }

    #[doc(hidden)]
    pub fn __handler(notifier: &'a Notifier) -> Self {
        Self::handler(notifier)
    }

    pub(crate) fn notify(&mut self, id: SourceId) {
        self.notifier.push(id);
    }

    #[doc(hidden)]
    pub fn __notifier(&self) -> &Notifier {
        self.notifier
    }

    fn host(&mut self) -> &mut HostCx<'a> {
        self.host.as_mut().expect("only a binding writes its hosts")
    }

    /// Writes some of host `node`'s properties through `patch`.
    #[doc(hidden)]
    pub fn __patch<N: WidgetVariant>(
        &mut self,
        node: u16,
        _tag: fn() -> Draft<N>,
        patch: impl FnOnce(&mut HostPatcher<'_, '_, N>) -> WidgetUpdateFlags,
    ) {
        let host = self.host();
        let id = host.hosts[usize::from(node)].expect("a binding writes a mounted host");
        host.ui.patch_node(id, |widgets, id, columns, cx| {
            let instance = N::unwrap_mut(widgets).expect("a binding patches its own host");
            patch(&mut HostPatcher::new(instance, id, columns, cx))
        });
    }

    /// Writes `value` as attribute `property` of host `node`, of `tag`'s
    /// type: alone when the property can be, by building the host again
    /// otherwise.
    #[doc(hidden)]
    pub fn __attr<N, P>(
        &mut self,
        node: u16,
        tag: fn() -> Draft<N>,
        property: impl FnOnce(&N::Properties) -> PropertyMarker<P>,
        value: impl IntoProp<P>,
    ) where
        N: WidgetVariant,
        P: Property,
        P::Scope: PatchScope<N>,
    {
        if <P::Scope as PatchScope<N>>::PATCHABLE {
            let marker = property(&N::Properties::default());
            let value = value.into_prop();
            self.__patch(node, tag, |patcher| patcher.__patch(marker, value));
        } else {
            self.__rebuild(node);
        }
    }

    /// Builds host `node` again from its current values: for an attribute
    /// that cannot be written alone (`style`).
    #[doc(hidden)]
    pub fn __rebuild(&mut self, node: u16) {
        let notifier = self.notifier;
        let host = self.host();
        let id = host.hosts[usize::from(node)].expect("a binding writes a mounted host");
        let draft = host.instance.clone().build_host(node, notifier);
        host.ui.update_node(id, draft.0);
    }

    /// Gives portal `node` the options its attributes now say.
    #[doc(hidden)]
    pub fn __portal(&mut self, node: u16) {
        let notifier = self.notifier;
        let host = self.host();
        let portal = host
            .portals
            .iter()
            .find(|portal| portal.node == node)
            .expect("a binding writes a mounted portal")
            .clone();
        let spec = host.instance.clone().portal(node, notifier);
        host.ui
            .update_overlay_entry(portal.entry, spec.options)
            .expect("a mounted portal has its entry");
        set_portal_anchor(host.ui, &portal, spec.anchor);
    }
}

/// What a hot reload did.
#[cfg(feature = "hotpatch")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct HotReport {
    /// Scopes whose component's code changed, or code it calls.
    pub changed: usize,
    /// Of those, the ones for code they call (`cargo xui dev` named them).
    pub called: usize,
    /// Scopes mounted again although unchanged, because the patch renamed
    /// some of their functions.
    pub stale: usize,
    /// Of those, the outermost, mounted again.
    pub remounted: usize,
    /// Scopes kept, with their state.
    pub kept: usize,
}

/// How many effects of each lane one flush ran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlushReport {
    pub memos: usize,
    pub blocks: usize,
    pub renders: usize,
    pub effects: usize,
}

impl FlushReport {
    fn total(&self) -> usize {
        self.memos + self.blocks + self.renders + self.effects
    }
}

/// A flush running more effects than this is taken to be a cycle through effects.
const MAX_RUNS: usize = 100_000;

/// Where a mounted scope stands.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Owner {
    /// A root, under a host of its own.
    Root(NodeId),
    /// A child component, at template node `node` of `instance`.
    Child { instance: InstanceId, node: u16 },
    /// A row of the block at template node `node` of `instance`.
    Row { instance: InstanceId, node: u16 },
    /// A portal's content, of `instance`, under the portal's own `layer`.
    Portal { instance: InstanceId, layer: NodeId },
    /// A window block's content, of `instance`, under the root `root` of
    /// window `window`'s tree.
    Window {
        instance: InstanceId,
        window: WindowId,
        root: NodeId,
    },
}

/// Where a pending mount goes. Opaque: only the runtime makes one.
#[derive(Clone, Copy, Debug)]
pub struct Place(pub(crate) Owner);

/// A scope's template, wherever it lives: a component's `const`, or a row's
/// `Rc` shared by the rows of one block.
pub(crate) struct Parts<'a, I> {
    pub(crate) nodes: &'a [StaticNode<I>],
    pub(crate) effects: &'a [EffectSpec<I>],
    pub(crate) children: &'a [ChildSpec<I>],
}

pub(crate) trait HasParts: Scope + Sized {
    fn parts(&self) -> Parts<'_, Self>;
    #[cfg(feature = "hotpatch")]
    /// A component's `__hot_fingerprint`; a row has none.
    fn fingerprint_fn() -> Option<fn() -> u64>;
    #[cfg(feature = "hotpatch")]
    /// A component's function name; a row has none.
    fn hot_name() -> Option<&'static str>;
}

impl<C: ComponentDef> HasParts for C {
    fn parts(&self) -> Parts<'_, Self> {
        let t = &C::TEMPLATE;
        Parts {
            nodes: t.nodes,
            effects: t.effects,
            children: t.children,
        }
    }
    #[cfg(feature = "hotpatch")]
    fn fingerprint_fn() -> Option<fn() -> u64> {
        Some(C::__hot_fingerprint)
    }
    #[cfg(feature = "hotpatch")]
    fn hot_name() -> Option<&'static str> {
        Some(C::__HOT_NAME)
    }
}

impl<P: Scope, D: 'static> HasParts for Row<P, D> {
    fn parts(&self) -> Parts<'_, Self> {
        let t: &RowParts<Self> = &self.template;
        Parts {
            nodes: &t.nodes,
            effects: &t.effects,
            children: &t.children,
        }
    }
    #[cfg(feature = "hotpatch")]
    fn fingerprint_fn() -> Option<fn() -> u64> {
        None
    }
    #[cfg(feature = "hotpatch")]
    fn hot_name() -> Option<&'static str> {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeTag {
    Host,
    Component(u16),
    /// A block or a slot: rows, kept in the scope's block states.
    Block,
    /// A portal: a row too, whose hosts are under the overlayer, outside
    /// the flow of the scope's other hosts.
    Portal,
    /// A window block: a row whose hosts are in another window's tree.
    Window,
}

/// The newest version of a template's function pointer: under `hotpatch`,
/// what the last patch put in its place; `f` otherwise.
#[inline(always)]
fn hot<F: Copy>(f: F) -> F {
    #[cfg(feature = "hotpatch")]
    return crate::hot::resolve(f);
    #[cfg(not(feature = "hotpatch"))]
    f
}

/// The type-erased face of a mounted scope.
pub(crate) trait AnyInstance {
    fn node_count(&self) -> usize;
    fn node(&self, index: u16) -> (NodeTag, Option<u16>);
    fn build_host(self: Rc<Self>, index: u16, notifier: &Notifier) -> HostDraft;
    fn effect_count(&self) -> usize;
    fn lane(&self, slot: u16) -> Lane;
    fn deps(&self, slot: u16) -> &'static [u16];
    fn output(&self, slot: u16) -> Option<u16>;
    fn block_node(&self, slot: u16) -> u16;
    fn source(&self, index: u16) -> SourceId;
    fn run(self: Rc<Self>, slot: u16, cx: &mut Cx<'_>);
    fn run_block(self: Rc<Self>, slot: u16, cx: &mut BlockCx<'_>);
    fn tick(
        self: Rc<Self>,
        slot: u16,
        cx: &mut Cx<'_>,
        frame: crate::clock::FrameTime,
    ) -> crate::ticker::Tick;
    fn prepare_children(self: Rc<Self>) -> Vec<Option<PendingMount>>;
    /// Child `child`'s mount, prepared again by the newest code.
    #[cfg(feature = "hotpatch")]
    fn prepare_child(self: Rc<Self>, child: u16) -> PendingMount;
    /// The component's fingerprint as the code that mounted it computes
    /// it, and as the newest code does; `None` for a row.
    #[cfg(feature = "hotpatch")]
    fn fingerprints(&self) -> Option<(u64, u64)>;
    /// Whether the newest patch has every function of the scope's template:
    /// if not, the scope would go on running the code that mounted it.
    #[cfg(feature = "hotpatch")]
    fn resolves(&self) -> bool;
    /// The component's function name; `None` for a row.
    #[cfg(feature = "hotpatch")]
    fn hot_name(&self) -> Option<&'static str>;
    /// What slot `index` mounts; `None` for a block.
    fn slot(self: Rc<Self>, index: u16) -> Option<super::Children>;
    fn portal(self: Rc<Self>, index: u16, notifier: &Notifier) -> super::PortalSpec;
    fn window(self: Rc<Self>, index: u16, notifier: &Notifier) -> super::WindowSpec;
    fn as_any(&self) -> &dyn Any;
}

impl<T: HasParts> AnyInstance for T {
    fn node_count(&self) -> usize {
        self.parts().nodes.len()
    }
    fn node(&self, index: u16) -> (NodeTag, Option<u16>) {
        let node = &self.parts().nodes[usize::from(index)];
        let tag = match node.kind {
            NodeKind::Host(_) => NodeTag::Host,
            NodeKind::Component(child) => NodeTag::Component(child),
            NodeKind::Block | NodeKind::Outlet(_) => NodeTag::Block,
            NodeKind::Portal(_) => NodeTag::Portal,
            NodeKind::Window(_) => NodeTag::Window,
        };
        (tag, node.parent)
    }
    fn build_host(self: Rc<Self>, index: u16, notifier: &Notifier) -> HostDraft {
        match self.parts().nodes[usize::from(index)].kind {
            NodeKind::Host(build) => hot(build)(&self, notifier),
            _ => unreachable!("not a host"),
        }
    }
    fn effect_count(&self) -> usize {
        self.parts().effects.len()
    }
    fn lane(&self, slot: u16) -> Lane {
        self.parts().effects[usize::from(slot)].lane
    }
    fn deps(&self, slot: u16) -> &'static [u16] {
        self.parts().effects[usize::from(slot)].deps
    }
    fn output(&self, slot: u16) -> Option<u16> {
        self.parts().effects[usize::from(slot)].output
    }
    fn block_node(&self, slot: u16) -> u16 {
        match self.parts().effects[usize::from(slot)].run {
            Run::Block(node, _) => node,
            Run::Cx(_) | Run::Tick(_) => unreachable!("not a block"),
        }
    }
    fn source(&self, index: u16) -> SourceId {
        Scope::source(self, index)
    }
    fn run(self: Rc<Self>, slot: u16, cx: &mut Cx<'_>) {
        match self.parts().effects[usize::from(slot)].run {
            Run::Cx(run) => hot(run)(&self, cx),
            Run::Block(..) | Run::Tick(_) => unreachable!("not run by a flush"),
        }
    }
    fn run_block(self: Rc<Self>, slot: u16, cx: &mut BlockCx<'_>) {
        match self.parts().effects[usize::from(slot)].run {
            Run::Block(_, run) => hot(run)(&self, cx),
            Run::Cx(_) | Run::Tick(_) => unreachable!("not a block"),
        }
    }
    fn tick(
        self: Rc<Self>,
        slot: u16,
        cx: &mut Cx<'_>,
        frame: crate::clock::FrameTime,
    ) -> crate::ticker::Tick {
        match self.parts().effects[usize::from(slot)].run {
            Run::Tick(tick) => hot(tick)(&self, cx, frame),
            _ => unreachable!("not a ticker"),
        }
    }
    fn prepare_children(self: Rc<Self>) -> Vec<Option<PendingMount>> {
        self.parts()
            .children
            .iter()
            .map(|child| Some(hot(child.prepare)(&self)))
            .collect()
    }
    #[cfg(feature = "hotpatch")]
    fn prepare_child(self: Rc<Self>, child: u16) -> PendingMount {
        hot(self.parts().children[usize::from(child)].prepare)(&self)
    }
    #[cfg(feature = "hotpatch")]
    fn fingerprints(&self) -> Option<(u64, u64)> {
        let fingerprint = T::fingerprint_fn()?;
        Some((fingerprint(), hot(fingerprint)()))
    }
    #[cfg(feature = "hotpatch")]
    fn hot_name(&self) -> Option<&'static str> {
        T::hot_name()
    }
    #[cfg(feature = "hotpatch")]
    fn resolves(&self) -> bool {
        use crate::hot::resolves;
        let parts = self.parts();
        T::fingerprint_fn().is_none_or(resolves)
            && parts.nodes.iter().all(|node| match node.kind {
                NodeKind::Host(build) => resolves(build),
                NodeKind::Outlet(children) => resolves(children),
                NodeKind::Portal(spec) => resolves(spec),
                NodeKind::Window(spec) => resolves(spec),
                NodeKind::Component(_) | NodeKind::Block => true,
            })
            && parts.effects.iter().all(|effect| match effect.run {
                Run::Cx(run) => resolves(run),
                Run::Block(_, run) => resolves(run),
                Run::Tick(tick) => resolves(tick),
            })
            && parts.children.iter().all(|child| resolves(child.prepare))
    }
    fn slot(self: Rc<Self>, index: u16) -> Option<super::Children> {
        match self.parts().nodes[usize::from(index)].kind {
            NodeKind::Outlet(children) => Some(hot(children)(&self)),
            _ => None,
        }
    }
    fn portal(self: Rc<Self>, index: u16, notifier: &Notifier) -> super::PortalSpec {
        match self.parts().nodes[usize::from(index)].kind {
            NodeKind::Portal(spec) => hot(spec)(&self, notifier),
            _ => unreachable!("not a portal"),
        }
    }
    fn window(self: Rc<Self>, index: u16, notifier: &Notifier) -> super::WindowSpec {
        match self.parts().nodes[usize::from(index)].kind {
            NodeKind::Window(spec) => hot(spec)(&self, notifier),
            _ => unreachable!("not a window block"),
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A mounted window block: the window it opened.
#[derive(Clone, Copy)]
struct MountedWindow {
    node: u16,
    window: WindowId,
}

/// A mounted portal: its overlay entry and the layer its content is under.
#[derive(Clone)]
struct MountedPortal {
    node: u16,
    entry: crate::widgets::OverlayEntryId,
    layer: NodeId,
    /// The host an anchor follows.
    target: Option<NodeId>,
    /// How long its content has to play its way out; see
    /// [`super::PortalSpec::exit`].
    exit: Option<std::time::Duration>,
    /// What its content reads under [`crate::system::portal::Closing`].
    closing: Signal<bool>,
    closing_read: super::ReadSignal<bool>,
}

/// Places `portal` against its target, or stops, as its `anchor` attribute
/// now says. What it is anchored to is what opened it: a press there is not
/// outside it.
fn set_portal_anchor(
    ui: &mut UiRuntime,
    portal: &MountedPortal,
    anchor: Option<crate::anchor::AnchorPlacement>,
) {
    let trigger = anchor.and(portal.target);
    ui.set_overlay_entry_trigger(portal.entry, trigger)
        .expect("a mounted portal has its entry");
    ui.set_anchor(
        portal.layer,
        anchor.map(|placement| (portal.target, placement)),
    );
}

struct Mounted {
    instance: Rc<dyn AnyInstance>,
    owner: Owner,
    /// The window whose tree its hosts are in.
    window: WindowId,
    /// The host each template node is; `None` for components and blocks.
    hosts: Vec<Option<NodeId>>,
    /// The child component each template node is.
    children: Vec<Option<InstanceId>>,
    scheduled: Vec<bool>,
    /// Block node → what its rows are.
    blocks: Vec<(u16, BlockState)>,
    /// Sources computed from the parent's, for `#[source]` props given an
    /// expression; effect slots after the template's.
    derived: Vec<Derived>,
    portals: Vec<MountedPortal>,
    windows: Vec<MountedWindow>,
    /// Leaving, and not in a closing portal's content: its effects no longer
    /// run, its hosts are gone, and its sources are kept for that content.
    inert: bool,
    /// What it provides its descendants as context.
    provided: Vec<Context>,
    /// Its tickers; dropping them unregisters them.
    ticks: Vec<crate::ticker::TickerHandle>,
    owned: Vec<SourceId>,
    /// Mount order: a scope is always mounted after the one it is in, so
    /// outer blocks run before inner ones.
    seq: u64,
}

type AppContexts = std::collections::HashMap<std::any::TypeId, (Box<dyn Any>, Box<dyn Any>)>;

/// Writes the context under `id` in `contexts` if `value` is new, and
/// notifies its readers; creates it on first use, and returns the source it
/// created then.
fn provide_under<T: PartialEq + 'static>(
    graph: &mut Graph,
    contexts: &mut AppContexts,
    id: std::any::TypeId,
    value: T,
) -> Option<SourceId> {
    if let Some((_, write)) = contexts.get(&id) {
        let signal = write
            .downcast_ref::<Signal<T>>()
            .expect("context of another type");
        // Through the graph rather than the notifier: only a context
        // someone reads leaves work behind, so the system's keys can be
        // written on every host event without asking for frames.
        signal.replace_if_changed(graph, value);
        return None;
    }
    let source = graph.insert();
    let signal = Signal::new(source, value);
    contexts.insert(id, (Box::new(signal.read_only()), Box::new(signal)));
    Some(source)
}

/// The contexts a scope mounted at `owner` sees, looked up on demand: its
/// ancestors', nearest first, then its window's, then the app's.
pub(crate) struct Contexts<'a> {
    instances: &'a SlotMap<InstanceId, Mounted>,
    /// The system's contexts of the window the scope is in.
    window: Option<&'a AppContexts>,
    app: &'a AppContexts,
    owner: Owner,
}

impl Contexts<'_> {
    /// The `ReadSignal` provided under `ty`.
    pub(crate) fn find(&self, ty: std::any::TypeId) -> Option<&dyn Any> {
        let mut owner = self.owner;
        while let Owner::Child { instance, .. }
        | Owner::Row { instance, .. }
        | Owner::Portal { instance, .. }
        | Owner::Window { instance, .. } = owner
        {
            let mounted = &self.instances[instance];
            if let Owner::Portal { layer, .. } = owner
                && ty == std::any::TypeId::of::<crate::system::portal::Closing>()
            {
                let portal = mounted.portals.iter().find(|portal| portal.layer == layer);
                return Some(&portal.expect("content of a mounted portal").closing_read);
            }
            if let Some((_, source)) = mounted.provided.iter().find(|(t, _)| *t == ty) {
                return Some(&**source);
            }
            owner = mounted.owner;
        }
        self.window
            .and_then(|window| window.get(&ty))
            .or_else(|| self.app.get(&ty))
            .map(|(read, _)| &**read)
    }
}

#[derive(Default)]
pub struct Runtime {
    graph: Graph,
    notifier: Notifier,
    instances: SlotMap<InstanceId, Mounted>,
    next_seq: u64,
    memos: BinaryHeap<Reverse<(u32, EffectId)>>,
    blocks: BinaryHeap<Reverse<(u64, EffectId)>>,
    renders: Vec<EffectId>,
    effects: VecDeque<EffectId>,
    tasks: super::tasks::Tasks,
    /// The app's contexts: under each type id, the `ReadSignal<T>` scopes
    /// read and the `Signal<T>` the app writes.
    contexts: AppContexts,
    /// Each window's contexts under the system's keys (`system::window`,
    /// `system::viewport`): what a scope in that window reads for them.
    window_contexts: std::collections::HashMap<WindowId, WindowContexts>,
    /// Unmounted scopes whose portals are playing their way out.
    leaving: Vec<Leaving>,
}

/// A scope unmounted while it had a portal with an `exit`: kept, inert
/// outside its portals' content, until that has had its time.
struct Leaving {
    id: InstanceId,
    /// Counts the exit down on the frames of the portals' window; dropping
    /// it stops it.
    _timer: crate::ticker::TickerHandle,
}

/// One window's system contexts, and the sources they are, to drop with
/// the window.
#[derive(Default)]
struct WindowContexts {
    contexts: AppContexts,
    sources: Vec<SourceId>,
}

impl Runtime {
    pub fn new() -> Self {
        Self::default()
    }

    /// A signal owned by the runtime rather than a component, e.g. app state
    /// handed to components as a prop.
    pub fn signal<T>(&mut self, value: T) -> Signal<T> {
        Signal::new(self.graph.insert(), value)
    }

    /// Runs `f`, which may write signals, as a handler would, and flushes.
    pub fn batch(&mut self, windows: &mut Windows, f: impl FnOnce(&mut Cx<'_>)) -> FlushReport {
        f(&mut Cx::handler(&self.notifier));
        self.flush(windows)
    }

    /// What every handler writes through.
    pub(crate) fn notifier(&self) -> &Notifier {
        &self.notifier
    }

    pub(crate) fn tasks(&self) -> &super::tasks::Tasks {
        &self.tasks
    }

    /// Where `resource!`'s futures run.
    pub(crate) fn tasks_mut(&mut self) -> &mut super::tasks::Tasks {
        &mut self.tasks
    }

    /// Writes the result a finished `resource!` future sent, if it is
    /// still wanted.
    pub(crate) fn finish_task(&mut self, (ticket, result): super::tasks::Finished) {
        if let Some(apply) = self.tasks.finish(ticket) {
            apply(result, &mut Cx::handler(&self.notifier));
        }
    }

    /// Whether a write is waiting for [`flush`](Self::flush).
    pub fn is_dirty(&self) -> bool {
        !self.notifier.is_empty() || !self.graph.pending.is_empty()
    }

    /// Mounts component `C` under `parent` and runs its first effects.
    pub fn mount<C: Component>(
        &mut self,
        windows: &mut Windows,
        parent: NodeId,
        props: <C::Instance as ComponentDef>::Props,
    ) -> InstanceId {
        let id = self.mount_into::<C::Instance>(windows, props, Place(Owner::Root(parent)));
        self.flush(windows);
        id
    }

    #[doc(hidden)]
    pub fn mount_into<C: ComponentDef>(
        &mut self,
        windows: &mut Windows,
        props: C::Props,
        place: Place,
    ) -> InstanceId {
        self.mount_with::<C>(windows, |_| props, place)
    }

    /// Mounts `C` with the props `props` resolves, which may derive sources
    /// of its own from its parent's.
    pub(crate) fn mount_with<C: ComponentDef>(
        &mut self,
        windows: &mut Windows,
        props: impl FnOnce(&mut PropCx<'_>) -> C::Props,
        place: Place,
    ) -> InstanceId {
        let mut prop_cx = PropCx {
            graph: &mut self.graph,
            owned: Vec::new(),
            derived: Vec::new(),
        };
        let props = props(&mut prop_cx);
        let (mut owned, derived) = (prop_cx.owned, prop_cx.derived);
        let window = self.window_at(windows, place.0);
        let mut mount_cx = MountCx {
            graph: &mut self.graph,
            owned: Vec::new(),
            contexts: Contexts {
                instances: &self.instances,
                window: self.window_contexts.get(&window).map(|w| &w.contexts),
                app: &self.contexts,
                owner: place.0,
            },
            provided: Vec::new(),
            tickers: windows.ui(window).tickers(),
            ticks: Vec::new(),
        };
        let instance = C::create(props, &mut mount_cx);
        owned.extend(mount_cx.owned);
        let (provided, ticks) = (mount_cx.provided, mount_cx.ticks);
        let instance: Rc<dyn AnyInstance> = Rc::new(instance);
        // Each `ticker!` gets its callback: the instance's, given a `Cx`.
        let tick_slots =
            (0..instance.effect_count() as u16).filter(|&slot| instance.lane(slot) == Lane::Tick);
        for (handle, slot) in ticks.iter().zip(tick_slots) {
            let (instance, notifier) = (instance.clone(), self.notifier.clone());
            handle.set_callback(Box::new(move |frame| {
                instance
                    .clone()
                    .tick(slot, &mut Cx::handler(&notifier), frame)
            }));
        }
        let id = self.mount_instance(windows, instance, owned, derived, provided, place.0);
        self.instances[id].ticks = ticks;
        id
    }

    /// Sets the app's context of type `T`, which scopes without an ancestor
    /// providing one read; a scope reading it reruns when it changes.
    pub fn provide_context<T: PartialEq + 'static>(&mut self, value: T) {
        let _ = provide_under(
            &mut self.graph,
            &mut self.contexts,
            std::any::TypeId::of::<T>(),
            value,
        );
    }

    /// Sets window `window`'s context under the key `K`, which `context!(K)`
    /// reads in the scopes in that window. Crate-private: the keys there are,
    /// the system's, are the host's to write, and each window has its own.
    pub(crate) fn provide_keyed<K: ContextKey>(&mut self, window: WindowId, value: K::Value) {
        let window = self.window_contexts.entry(window).or_default();
        let created = provide_under(
            &mut self.graph,
            &mut window.contexts,
            std::any::TypeId::of::<K>(),
            value,
        );
        window.sources.extend(created);
    }

    /// What the system's keys read in window `window` before its host
    /// reports anything.
    pub(crate) fn provide_window_defaults(&mut self, window: WindowId) {
        use crate::system::{viewport, window as w};
        self.provide_keyed::<w::Fullscreen>(window, false);
        self.provide_keyed::<w::AppCaptionButtons>(window, false);
        self.provide_keyed::<w::Maximized>(window, false);
        self.provide_keyed::<w::Minimized>(window, false);
        self.provide_keyed::<w::Focused>(window, true);
        self.provide_keyed::<w::Visible>(window, true);
        self.provide_keyed::<viewport::LogicalSize>(window, crate::core::Size::<f32>::ZERO);
        self.provide_keyed::<viewport::ScaleFactor>(window, 1.0);
        self.provide_keyed::<crate::system::portal::Closing>(window, false);
    }

    /// Drops window `window`'s system contexts, once nothing in it is left
    /// to read them.
    fn forget_window(&mut self, window: WindowId) {
        if let Some(contexts) = self.window_contexts.remove(&window) {
            for source in contexts.sources {
                self.graph.remove(source);
            }
        }
    }

    /// Window `window`'s value under the key `K`, read without subscribing.
    #[cfg(test)]
    pub(crate) fn keyed<K: ContextKey>(&self, window: WindowId) -> K::Value
    where
        K::Value: Clone,
    {
        let (read, _) = &self.window_contexts[&window].contexts[&std::any::TypeId::of::<K>()];
        read.downcast_ref::<super::ReadSignal<K::Value>>()
            .expect("context under another type's id")
            .get()
    }

    pub(crate) fn mount_row<P: Scope, D: 'static>(
        &mut self,
        windows: &mut Windows,
        parent: Rc<P>,
        data: D,
        template: Rc<RowParts<Row<P, D>>>,
        owner: Owner,
    ) -> InstanceId {
        let source = self.graph.insert();
        let row = Row {
            parent,
            data: Signal::new(source, data),
            template,
        };
        self.mount_instance(
            windows,
            Rc::new(row),
            vec![source],
            Vec::new(),
            Vec::new(),
            owner,
        )
    }

    /// Binds the scope's effects to its sources, builds its hosts (mounting
    /// child components in place), writes its render bindings and runs its
    /// blocks. Its `effect!`s wait for the next flush.
    fn mount_instance(
        &mut self,
        windows: &mut Windows,
        instance: Rc<dyn AnyInstance>,
        owned: Vec<SourceId>,
        derived: Vec<Derived>,
        provided: Vec<Context>,
        owner: Owner,
    ) -> InstanceId {
        let mut pending = instance.clone().prepare_children();
        let effects = instance.effect_count();
        let count = instance.node_count();
        let window = self.window_at(windows, owner);
        self.next_seq += 1;
        let id = self.instances.insert(Mounted {
            instance: instance.clone(),
            owner,
            window,
            hosts: vec![None; count],
            children: vec![None; count],
            scheduled: vec![false; effects + derived.len()],
            blocks: Vec::new(),
            derived,
            portals: Vec::new(),
            windows: Vec::new(),
            inert: false,
            provided,
            ticks: Vec::new(),
            owned,
            seq: self.next_seq,
        });

        // Binding: the template's static dependency lists, resolved to this
        // scope's sources. Done before children mount so a child bound to
        // one of this scope's memos sees that memo's level.
        for slot in 0..effects as u16 {
            let effect = EffectId { instance: id, slot };
            let mut level = 0;
            for &dep in instance.deps(slot) {
                level = level.max(self.graph.subscribe(instance.source(dep), effect));
            }
            if let Some(output) = instance.output(slot) {
                self.graph.set_level(instance.source(output), level + 1);
            }
        }
        for (i, derived) in self.instances[id].derived.iter().enumerate() {
            let effect = EffectId {
                instance: id,
                slot: (effects + i) as u16,
            };
            let mut level = 0;
            for &dep in &derived.deps {
                level = level.max(self.graph.subscribe(dep, effect));
            }
            self.graph.set_level(derived.output, level + 1);
        }

        for index in 0..count as u16 {
            match instance.node(index).0 {
                NodeTag::Host => {
                    let draft = instance.clone().build_host(index, &self.notifier);
                    let ui = windows.ui_mut(window);
                    let host = ui.create_node(draft.0);
                    let (parent, before) =
                        (self.parent_host(id, index), self.host_after(id, index));
                    ui.place(parent, host, before);
                    self.instances[id].hosts[usize::from(index)] = Some(host);
                }
                NodeTag::Component(child) => {
                    let mount = pending[usize::from(child)]
                        .take()
                        .expect("child mounted twice");
                    let child = mount(
                        self,
                        windows,
                        Place(Owner::Child {
                            instance: id,
                            node: index,
                        }),
                    );
                    self.instances[id].children[usize::from(index)] = Some(child);
                }
                NodeTag::Block => {
                    // A slot mounts its content now, in order; a block when it runs.
                    if let Some(children) = instance.clone().slot(index) {
                        let row = children.mount(
                            self,
                            windows,
                            Owner::Row {
                                instance: id,
                                node: index,
                            },
                        );
                        let mut state = BlockState::default();
                        state.rows.extend(row);
                        self.put_block(id, index, state);
                    }
                }
                NodeTag::Portal => self.mount_portal(windows, id, index),
                NodeTag::Window => self.mount_window(windows, id, index),
            }
        }

        for slot in 0..effects as u16 {
            let effect = EffectId { instance: id, slot };
            match instance.lane(slot) {
                Lane::Memo => {}
                Lane::Block | Lane::Render => self.run(windows, effect),
                Lane::Effect => self.graph.pending.push(effect),
                Lane::Tick => {}
            }
        }
        id
    }

    /// Mounts portal `node`: a layer of its own under the overlayer, which is
    /// the overlay entry, and the content in it.
    fn mount_portal(&mut self, windows: &mut Windows, id: InstanceId, node: u16) {
        let spec = self.instances[id]
            .instance
            .clone()
            .portal(node, &self.notifier);
        let window = self.instances[id].window;
        let owner = self.parent_host(id, node);
        let ui = windows.ui_mut(window);
        let (entry, layer) = ui
            .mount_overlay(spec.tier, owner, spec.options)
            .expect("portal entry could not be mounted");
        ui.set_overlay_entry_dismiss(entry, spec.on_dismiss)
            .expect("portal entry disappeared while recording its dismiss handler");
        // Directly under the root, or in another portal, there is no host to
        // follow.
        let target =
            (owner != ui.root() && ui.parent(owner) != Some(ui.root_overlayer())).then_some(owner);
        let source = self.graph.insert();
        let closing = Signal::new(source, false);
        let portal = MountedPortal {
            node,
            entry,
            layer,
            target,
            exit: spec.exit,
            closing_read: closing.read_only(),
            closing,
        };
        set_portal_anchor(ui, &portal, spec.anchor);
        ui.set_anchor_on_place(layer, spec.on_place);
        let mounted = &mut self.instances[id];
        mounted.owned.push(source);
        mounted.portals.push(portal);
        let row = spec.content.mount(
            self,
            windows,
            Owner::Portal {
                instance: id,
                layer,
            },
        );
        let mut state = BlockState::default();
        state.rows.extend(row);
        self.put_block(id, node, state);
    }

    /// Opens a window for window block `node` and mounts its content as the
    /// window's tree. The window's system keys start at their defaults.
    fn mount_window(&mut self, windows: &mut Windows, id: InstanceId, node: u16) {
        let spec = self.instances[id]
            .instance
            .clone()
            .window(node, &self.notifier);
        let window = windows.open(spec.options, spec.on_close_requested);
        self.provide_window_defaults(window);
        let root = windows.ui(window).root();
        let row = spec.content.mount(
            self,
            windows,
            Owner::Window {
                instance: id,
                window,
                root,
            },
        );
        let mut state = BlockState::default();
        state.rows.extend(row);
        self.put_block(id, node, state);
        self.instances[id]
            .windows
            .push(MountedWindow { node, window });
    }

    /// The window a scope mounted at `owner` is in: a root's is its host's,
    /// anything else's the scope it is mounted in.
    fn window_at(&self, windows: &Windows, owner: Owner) -> WindowId {
        match owner {
            Owner::Root(host) => windows.window_of(host),
            Owner::Window { window, .. } => window,
            Owner::Child { instance, .. }
            | Owner::Row { instance, .. }
            | Owner::Portal { instance, .. } => self.instances[instance].window,
        }
    }

    /// The host a node's hosts go under.
    fn parent_host(&self, id: InstanceId, node: u16) -> NodeId {
        let mounted = &self.instances[id];
        if let Some(parent) = mounted.instance.node(node).1 {
            return mounted.hosts[usize::from(parent)]
                .expect("a parent is mounted before its children");
        }
        match mounted.owner {
            Owner::Root(host) => host,
            Owner::Portal { layer, .. } => layer,
            Owner::Window { root, .. } => root,
            Owner::Child { instance, node } | Owner::Row { instance, node } => {
                self.parent_host(instance, node)
            }
        }
    }

    /// The first host after node `node`'s hosts under their parent host:
    /// what a node's hosts are placed before. `None` places them last.
    fn host_after(&self, id: InstanceId, node: u16) -> Option<NodeId> {
        let mounted = &self.instances[id];
        let parent = mounted.instance.node(node).1;
        for next in node + 1..mounted.instance.node_count() as u16 {
            if mounted.instance.node(next).1 == parent
                && let Some(host) = self.first_host(id, next)
            {
                return Some(host);
            }
        }
        if parent.is_some() {
            return None;
        }
        match mounted.owner {
            Owner::Root(_) | Owner::Portal { .. } | Owner::Window { .. } => None,
            Owner::Child { instance, node } => self.host_after(instance, node),
            Owner::Row { instance, node } => {
                let rows = self.block(instance, node).map_or(&[][..], |b| &b.rows[..]);
                let at = rows.iter().position(|row| *row == id);
                let later = at.map_or(&[][..], |at| &rows[at + 1..]);
                later
                    .iter()
                    .find_map(|row| self.first_top_host(*row))
                    .or_else(|| self.host_after(instance, node))
            }
        }
    }

    fn block(&self, id: InstanceId, node: u16) -> Option<&BlockState> {
        self.instances[id]
            .blocks
            .iter()
            .find(|(n, _)| *n == node)
            .map(|(_, b)| b)
    }

    /// The first host node `node` stands for, if it has any yet.
    fn first_host(&self, id: InstanceId, node: u16) -> Option<NodeId> {
        let mounted = &self.instances[id];
        match mounted.instance.node(node).0 {
            NodeTag::Host => mounted.hosts[usize::from(node)],
            NodeTag::Component(_) => {
                mounted.children[usize::from(node)].and_then(|child| self.first_top_host(child))
            }
            NodeTag::Block => self
                .block(id, node)?
                .rows
                .iter()
                .find_map(|row| self.first_top_host(*row)),
            NodeTag::Portal | NodeTag::Window => None,
        }
    }

    fn first_top_host(&self, id: InstanceId) -> Option<NodeId> {
        let instance = &self.instances[id].instance;
        (0..instance.node_count() as u16)
            .filter(|&node| instance.node(node).1.is_none())
            .find_map(|node| self.first_host(id, node))
    }

    /// The hosts directly under the scope's parent host, in order.
    fn top_hosts(&self, id: InstanceId, out: &mut Vec<NodeId>) {
        let mounted = &self.instances[id];
        for node in 0..mounted.instance.node_count() as u16 {
            let (tag, parent) = mounted.instance.node(node);
            if parent.is_some() {
                continue;
            }
            match tag {
                NodeTag::Host => out.extend(mounted.hosts[usize::from(node)]),
                NodeTag::Component(_) => {
                    if let Some(child) = mounted.children[usize::from(node)] {
                        self.top_hosts(child, out);
                    }
                }
                NodeTag::Block => {
                    for &row in self.block(id, node).map_or(&[][..], |b| &b.rows[..]) {
                        self.top_hosts(row, out);
                    }
                }
                NodeTag::Portal | NodeTag::Window => {}
            }
        }
    }

    /// Unmounts `id` and everything mounted in it, dropping their
    /// subscriptions, sources and hosts.
    ///
    /// A portal in it with an `exit` ([`super::PortalSpec::exit`]) keeps it
    /// a while: what it has outside portals goes now, the rest once the
    /// content has played its way out.
    pub fn unmount(&mut self, windows: &mut Windows, id: InstanceId) {
        if !self.instances.contains_key(id) {
            return;
        }
        // Scopes leaving from in it hold on to its sources: they go first.
        self.finish_leaving_in(windows, id);
        if !self.is_leaving(id) && self.leave(windows, id) {
            return;
        }
        self.unmount_now(windows, id);
    }

    fn unmount_now(&mut self, windows: &mut Windows, id: InstanceId) {
        let left = self.leaving.iter().position(|leaving| leaving.id == id);
        let left = left.map(|at| self.leaving.swap_remove(at));
        let mut hosts = Vec::new();
        // A leaving scope's went when it started to leave.
        if left.is_none() {
            self.top_hosts(id, &mut hosts);
        }
        let mut portals = Vec::new();
        self.portals_within(id, &mut portals);
        let mut opened = Vec::new();
        self.windows_within(id, &mut opened);
        let window = self.instances[id].window;
        self.release(id);
        let ui = windows.ui_mut(window);
        for host in hosts {
            ui.remove_subtree(host);
        }
        // A portal is in the window of the scope that has it, which a window
        // block inside `id` may have opened: before that window closes.
        // Inner ones first: an entry takes those stacked in it along.
        for (window, portal) in portals.into_iter().rev() {
            let ui = windows.ui_mut(window);
            ui.unmount_overlay(portal.entry)
                .expect("portal entry missing");
        }
        // Removed rather than dropped with the tree, so what is kept per node
        // outside it (text layouts, a backend's resources) hears they are gone.
        for (window, hosts) in opened {
            let ui = windows.ui_mut(window);
            for host in hosts {
                ui.remove_subtree(host);
            }
            windows.close(window);
            self.forget_window(window);
        }
    }

    /// Starts `id` leaving, if a portal in it has an `exit` to play: its
    /// hosts outside portals go, its portals close, and everything outside
    /// their content turns inert. Returns whether it did. A scope that opened
    /// a window goes at once: a window has no way out to play.
    fn leave(&mut self, windows: &mut Windows, id: InstanceId) -> bool {
        let mut portals = Vec::new();
        self.portals_within(id, &mut portals);
        let Some(exit) = portals.iter().filter_map(|(_, portal)| portal.exit).max() else {
            return false;
        };
        let mut opened = Vec::new();
        self.windows_within(id, &mut opened);
        if !opened.is_empty() {
            return false;
        }
        let window = self.instances[id].window;
        let mut hosts = Vec::new();
        self.top_hosts(id, &mut hosts);
        self.make_inert(id);
        let ui = windows.ui_mut(window);
        for host in hosts {
            ui.remove_subtree(host);
        }
        // Every one in it, those without an `exit` too: they are on their way
        // out with it, and play what they can in its time.
        for (_, portal) in &portals {
            ui.close_overlay(portal.entry)
                .expect("a mounted portal has its entry");
            portal.closing.replace_if_changed(&mut self.graph, true);
        }
        let notifier = self.notifier.clone();
        let mut start = None;
        let timer = ui.tickers().install(Box::new(move |frame| {
            // From the frame it started closing in, which came before this one.
            let start =
                *start.get_or_insert_with(|| frame.timestamp().saturating_sub(frame.delta()));
            if frame.timestamp().saturating_sub(start) < exit {
                return crate::ticker::Tick::Continue;
            }
            notifier.expire(id);
            crate::ticker::Tick::Stop
        }));
        self.leaving.push(Leaving { id, _timer: timer });
        true
    }

    /// Turns `id` and what is mounted in it inert, but for portals' content.
    fn make_inert(&mut self, id: InstanceId) {
        let mounted = &mut self.instances[id];
        mounted.inert = true;
        // Its tickers stop with it.
        mounted.ticks.clear();
        let instance = mounted.instance.clone();
        let rows = mounted
            .blocks
            .iter()
            .filter(|(node, _)| instance.node(*node).0 != NodeTag::Portal)
            .flat_map(|(_, block)| block.rows.iter());
        let inner: Vec<_> = mounted
            .children
            .iter()
            .flatten()
            .chain(rows)
            .copied()
            .collect();
        for inner in inner {
            self.make_inert(inner);
        }
    }

    fn is_leaving(&self, id: InstanceId) -> bool {
        self.leaving.iter().any(|leaving| leaving.id == id)
    }

    /// Unmounts the scopes leaving from inside `id`, innermost first.
    fn finish_leaving_in(&mut self, windows: &mut Windows, id: InstanceId) {
        while let Some(inner) = self
            .leaving
            .iter()
            .map(|leaving| leaving.id)
            .find(|&leaving| leaving != id && self.is_within(leaving, id))
        {
            self.finish_leaving_in(windows, inner);
            self.unmount_now(windows, inner);
        }
    }

    /// Whether `id` was mounted inside `ancestor`. A leaving scope is no
    /// longer in its parent's rows, but its owner still names the parent.
    fn is_within(&self, id: InstanceId, ancestor: InstanceId) -> bool {
        let mut owner = self.instances[id].owner;
        while let Owner::Child { instance, .. }
        | Owner::Row { instance, .. }
        | Owner::Portal { instance, .. }
        | Owner::Window { instance, .. } = owner
        {
            if instance == ancestor {
                return true;
            }
            owner = self.instances[instance].owner;
        }
        false
    }

    /// Unmounts the leaving scopes whose portals have had their time.
    fn finish_expired(&mut self, windows: &mut Windows) {
        for id in self.notifier.take_expired() {
            if self.is_leaving(id) {
                self.finish_leaving_in(windows, id);
                self.unmount_now(windows, id);
            }
        }
    }

    /// The windows window blocks in `id` and in everything mounted in it
    /// opened, each with its content's hosts, which are in that window's tree.
    fn windows_within(&self, id: InstanceId, out: &mut Vec<(WindowId, Vec<NodeId>)>) {
        let mounted = &self.instances[id];
        for &MountedWindow { node, window } in &mounted.windows {
            let mut hosts = Vec::new();
            for &row in self.block(id, node).map_or(&[][..], |b| &b.rows[..]) {
                self.top_hosts(row, &mut hosts);
            }
            out.push((window, hosts));
        }
        let rows = mounted
            .blocks
            .iter()
            .flat_map(|(_, block)| block.rows.iter());
        for &inner in mounted.children.iter().flatten().chain(rows) {
            self.windows_within(inner, out);
        }
    }

    /// The portals of `id` and of everything mounted in it, whose layers are
    /// not under any of their hosts.
    fn portals_within(&self, id: InstanceId, out: &mut Vec<(WindowId, MountedPortal)>) {
        let mounted = &self.instances[id];
        out.extend(
            mounted
                .portals
                .iter()
                .map(|portal| (mounted.window, portal.clone())),
        );
        let rows = mounted
            .blocks
            .iter()
            .flat_map(|(_, block)| block.rows.iter());
        for &inner in mounted.children.iter().flatten().chain(rows) {
            self.portals_within(inner, out);
        }
    }

    fn release(&mut self, id: InstanceId) {
        let Some(mounted) = self.instances.remove(id) else {
            return;
        };
        // Inner scopes first: they may be bound to this one's sources.
        let rows = mounted
            .blocks
            .iter()
            .flat_map(|(_, block)| block.rows.iter());
        for &inner in mounted.children.iter().flatten().chain(rows) {
            self.release(inner);
        }
        let instance = &mounted.instance;
        let effects = instance.effect_count();
        for slot in 0..effects as u16 {
            for &dep in instance.deps(slot) {
                self.graph
                    .unsubscribe(instance.source(dep), EffectId { instance: id, slot });
            }
        }
        for (i, derived) in mounted.derived.iter().enumerate() {
            for &dep in &derived.deps {
                self.graph.unsubscribe(
                    dep,
                    EffectId {
                        instance: id,
                        slot: (effects + i) as u16,
                    },
                );
            }
        }
        for source in mounted.owned {
            self.graph.remove(source);
        }
    }

    pub(crate) fn take_block(&mut self, owner: InstanceId, node: u16) -> BlockState {
        let blocks = &mut self.instances[owner].blocks;
        blocks
            .iter()
            .position(|(n, _)| *n == node)
            .map(|at| blocks.swap_remove(at).1)
            .unwrap_or_default()
    }

    pub(crate) fn put_block(&mut self, owner: InstanceId, node: u16, state: BlockState) {
        self.instances[owner].blocks.push((node, state));
    }

    /// Writes a kept row's data; its bindings rerun only if it changed.
    pub(crate) fn replace_row_data<P: Scope, D: PartialEq + 'static>(
        &mut self,
        row: InstanceId,
        data: D,
    ) {
        let row = self.instances[row]
            .instance
            .as_any()
            .downcast_ref::<Row<P, D>>()
            .expect("row of another type");
        row.data.replace_if_changed(&mut self.graph, data);
    }

    /// Places the rows' hosts in the rows' order, where the block stands.
    /// Last first, each before the one after it: a host already there
    /// stays, so rows in order move nothing.
    pub(crate) fn order_rows(
        &mut self,
        windows: &mut Windows,
        owner: InstanceId,
        node: u16,
        rows: &[InstanceId],
    ) {
        let (parent, mut before) = (self.parent_host(owner, node), self.host_after(owner, node));
        let mut hosts = Vec::new();
        for &row in rows {
            self.top_hosts(row, &mut hosts);
        }
        let ui = windows.ui_mut(self.instances[owner].window);
        for host in hosts.into_iter().rev() {
            ui.place(parent, host, before);
            before = Some(host);
        }
    }

    /// Settles every pending write: memos by level, then blocks outermost
    /// first, then render bindings, then effects; an effect's writes start
    /// the next round.
    pub fn flush(&mut self, windows: &mut Windows) -> FlushReport {
        self.finish_expired(windows);
        let mut report = FlushReport::default();
        loop {
            self.schedule_pending();
            let (effect, count) = if let Some(Reverse((_, effect))) = self.memos.pop() {
                (effect, &mut report.memos)
            } else if let Some(Reverse((_, effect))) = self.blocks.pop() {
                (effect, &mut report.blocks)
            } else if let Some(effect) = self.renders.pop() {
                (effect, &mut report.renders)
            } else if let Some(effect) = self.effects.pop_front() {
                (effect, &mut report.effects)
            } else {
                return report;
            };
            *count += 1;
            assert!(
                report.total() < MAX_RUNS,
                "flush did not settle after {MAX_RUNS} runs; an effect probably feeds itself"
            );
            self.run(windows, effect);
        }
    }

    fn schedule_pending(&mut self) {
        for spawn in self.notifier.take_spawns() {
            self.tasks.start(spawn);
        }
        self.graph.drain(&self.notifier);
        for effect in std::mem::take(&mut self.graph.pending) {
            // Ids from unmounted scopes are dropped here, once, and those of
            // inert ones.
            let Some(mounted) = self
                .instances
                .get_mut(effect.instance)
                .filter(|mounted| !mounted.inert)
            else {
                continue;
            };
            let scheduled = &mut mounted.scheduled[usize::from(effect.slot)];
            if *scheduled {
                continue;
            }
            *scheduled = true;
            let instance = &mounted.instance;
            let effects = instance.effect_count();
            if let Some(derived) = usize::from(effect.slot)
                .checked_sub(effects)
                .map(|i| &mounted.derived[i])
            {
                self.memos
                    .push(Reverse((self.graph.level(derived.output), effect)));
                continue;
            }
            match instance.lane(effect.slot) {
                Lane::Memo => {
                    let output = instance.output(effect.slot).expect("memo without output");
                    self.memos
                        .push(Reverse((self.graph.level(instance.source(output)), effect)));
                }
                Lane::Block => self.blocks.push(Reverse((mounted.seq, effect))),
                Lane::Render => self.renders.push(effect),
                Lane::Effect => self.effects.push_back(effect),
                Lane::Tick => unreachable!("a ticker has no dependencies"),
            }
        }
    }

    fn run(&mut self, windows: &mut Windows, effect: EffectId) {
        // A block may have unmounted this scope since it was scheduled, or
        // it may have started leaving.
        let Some(mounted) = self
            .instances
            .get_mut(effect.instance)
            .filter(|mounted| !mounted.inert)
        else {
            return;
        };
        mounted.scheduled[usize::from(effect.slot)] = false;
        let instance = mounted.instance.clone();
        if let Some(i) = usize::from(effect.slot).checked_sub(instance.effect_count()) {
            (mounted.derived[i].run)(&mut Cx::handler(&self.notifier));
            return;
        }
        match instance.lane(effect.slot) {
            Lane::Block => {
                let node = instance.block_node(effect.slot);
                let mut cx = BlockCx {
                    runtime: self,
                    windows,
                    owner: effect.instance,
                    node,
                };
                instance.run_block(effect.slot, &mut cx);
            }
            Lane::Effect => instance.run(effect.slot, &mut Cx::handler(&self.notifier)),
            Lane::Tick => unreachable!("a ticker is run by the frame loop"),
            Lane::Memo | Lane::Render => {
                let Self {
                    instances,
                    notifier,
                    ..
                } = self;
                let mounted = &instances[effect.instance];
                let mut cx = Cx {
                    notifier,
                    host: Some(HostCx {
                        ui: windows.ui_mut(mounted.window),
                        hosts: &mounted.hosts,
                        portals: &mounted.portals,
                        instance: &instance,
                    }),
                };
                instance.clone().run(effect.slot, &mut cx);
            }
        }
    }

    pub fn graph(&self) -> &Graph {
        &self.graph
    }

    /// After a hot patch: mounts again, in place, each component whose code
    /// changed (and with it what it mounted), keeping every other scope and
    /// its state, then reruns every binding so the kept scopes show what the
    /// new code computes. `Err` when a root changed: the app mounts again.
    #[cfg(feature = "hotpatch")]
    pub(crate) fn hot_reload(&mut self, windows: &mut Windows) -> Result<HotReport, ()> {
        use rustc_hash::FxHashSet;
        let remount = crate::hot::take_remount();
        let mut stale = 0;
        let mut called = 0;
        let mut changed: FxHashSet<InstanceId> = FxHashSet::default();
        for (id, mounted) in &self.instances {
            let edited = mounted
                .instance
                .fingerprints()
                .is_some_and(|(old, new)| old != new);
            // Its code is the same, but what it calls is not: a prop that
            // reads no source, or a handler, holds the old.
            let calls = !edited
                && mounted
                    .instance
                    .hot_name()
                    .is_some_and(|name| remount.contains(name));
            let renamed = !edited && !calls && !mounted.instance.resolves();
            if !edited && !calls && !renamed {
                continue;
            }
            stale += usize::from(renamed);
            called += usize::from(calls);
            // A row has no code of its own: its component's is what changed.
            let mut id = id;
            while self.instances[id].instance.fingerprints().is_none() {
                match self.instances[id].owner {
                    Owner::Child { instance, .. }
                    | Owner::Row { instance, .. }
                    | Owner::Portal { instance, .. }
                    | Owner::Window { instance, .. } => id = instance,
                    Owner::Root(_) => return Err(()),
                }
            }
            changed.insert(id);
        }
        // Only the outermost: what is inside one is mounted again with it.
        let outermost: Vec<(InstanceId, Owner)> = changed
            .iter()
            .filter(|&&id| {
                let mut owner = self.instances[id].owner;
                while let Owner::Child { instance, .. }
                | Owner::Row { instance, .. }
                | Owner::Portal { instance, .. }
                | Owner::Window { instance, .. } = owner
                {
                    if changed.contains(&instance) {
                        return false;
                    }
                    owner = self.instances[instance].owner;
                }
                true
            })
            .map(|&id| (id, self.instances[id].owner))
            .collect();
        let mut report = HotReport {
            changed: changed.len() - stale.min(changed.len()),
            called,
            stale,
            remounted: outermost.len(),
            kept: self.instances.len() - changed.len(),
        };
        for &(id, owner) in &outermost {
            let Owner::Child {
                instance: parent,
                node,
            } = owner
            else {
                // A root, mounted by the app (rows were replaced by their
                // component above).
                return Err(());
            };
            let NodeTag::Component(child) = self.instances[parent].instance.node(node).0 else {
                unreachable!("a child stands at a component node");
            };
            let mount = self.instances[parent].instance.clone().prepare_child(child);
            self.unmount(windows, id);
            self.instances[parent].children[usize::from(node)] = None;
            let new = mount(
                self,
                windows,
                Place(Owner::Child {
                    instance: parent,
                    node,
                }),
            );
            self.instances[parent].children[usize::from(node)] = Some(new);
        }
        // Every binding of every scope again (not `effect!`s: they act).
        // Code a kept scope calls may have changed without the scope.
        for (id, mounted) in &self.instances {
            let effects = mounted.instance.effect_count();
            for slot in 0..(effects + mounted.derived.len()) as u16 {
                if usize::from(slot) < effects
                    && matches!(mounted.instance.lane(slot), Lane::Effect | Lane::Tick)
                {
                    continue;
                }
                self.graph.pending.push(EffectId { instance: id, slot });
            }
        }
        report.kept = report.kept.min(self.instances.len());
        self.flush(windows);
        Ok(report)
    }

    /// A mounted component's instance, for tests and tools.
    pub fn instance<C: Component>(&self, id: InstanceId) -> Option<&C::Instance> {
        self.instances.get(id)?.instance.as_any().downcast_ref()
    }

    /// The hosts a mounted scope puts under its parent host, in order.
    pub fn hosts(&self, id: InstanceId) -> Vec<NodeId> {
        let mut out = Vec::new();
        if self.instances.contains_key(id) {
            self.top_hosts(id, &mut out);
        }
        out
    }
}
