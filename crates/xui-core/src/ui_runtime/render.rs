use xui_interface::NodeId;

use crate::render::RenderWorld;

pub(crate) struct RenderSystem {
    pub world: RenderWorld,
}

impl RenderSystem {
    pub fn new(root: NodeId) -> Self {
        Self {
            world: RenderWorld::new(root),
        }
    }

    #[cfg(test)]
    pub(crate) fn has_binding(&self, host: NodeId) -> bool {
        self.world.contains_node(host)
    }
}
