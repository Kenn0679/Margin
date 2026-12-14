use serde::{Deserialize, Serialize};

use super::draw::Painter;
use super::window::{HitMap, PointerEvent};
use windows::core::Result;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelId {
    Music,
}

impl PanelId {
    pub const ALL: [Self; 1] = [Self::Music];
}

pub trait Panel {
    type Scene<'a>;

    fn open(&mut self);
    fn close(&mut self);
    fn draw(
        &self,
        painter: &Painter<'_>,
        hits: Option<&mut HitMap>,
        scene: Self::Scene<'_>,
    ) -> Result<()>;
    fn action(&mut self, id: u32);
    fn event(&mut self, event: PointerEvent);
    fn on_hover(&mut self, _hovered: bool) {}
    fn holds_open(&self) -> bool {
        false
    }
}
