//! Geometry shared by the Canvas dashboard and the Zen Rail dashboard popover.

use super::{Rect, Size};

pub(crate) const PREFERRED_SIZE: Size = Size::new(848.0, 400.0);
pub(crate) const MIN_SIZE: Size = Size::new(640.0, 320.0);
const SHORT_SIZE: Size = Size::new(384.0, 232.0);
const PADDING: f32 = 16.0;
const TELEMETRY_HEIGHT: f32 = 80.0;
const POPUP_ACTION_HEIGHT: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Weather,
    System,
    Power,
    Notes,
}

impl Section {
    pub(crate) const ALL: [Self; 4] = [Self::Weather, Self::System, Self::Power, Self::Notes];

    const fn index(self) -> usize {
        match self {
            Self::Weather => 0,
            Self::System => 1,
            Self::Power => 2,
            Self::Notes => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Canvas,
    Compact(Section),
    Expanded,
}

impl View {
    pub(crate) fn fit(self, requested: Size, available: Size) -> Size {
        let (want, min) = match self {
            Self::Canvas => (requested, MIN_SIZE),
            Self::Compact(_) => (SHORT_SIZE, SHORT_SIZE),
            Self::Expanded => (PREFERRED_SIZE, MIN_SIZE),
        };
        Size::new(
            want.width.max(min.width).min(available.width.max(1.0)),
            want.height.max(min.height).min(available.height.max(1.0)),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sections(u8);

impl Sections {
    pub(crate) fn insert(&mut self, section: Section) {
        self.0 |= 1 << section.index();
    }

    pub(crate) fn contains(self, section: Section) -> bool {
        self.0 & (1 << section.index()) != 0
    }
}

#[derive(Debug)]
pub(crate) struct Layout {
    pub(crate) frame: Rect,
    pub(crate) action: Option<Rect>,
    pub(crate) dividers: Vec<Rect>,
    sections: [Option<Rect>; 4],
}

impl Layout {
    fn set(&mut self, section: Section, rect: Rect) {
        self.sections[section.index()] = Some(rect);
    }

    pub(crate) fn section(&self, section: Section) -> Option<Rect> {
        self.sections[section.index()]
    }
}

pub(crate) fn layout(size: Size, view: View, visible: Sections) -> Layout {
    let frame = Rect::from_size(size.width, size.height);
    let pad = PADDING.min(size.width.min(size.height) * 0.10);
    let mut body = frame.inset(pad, pad);
    let mut out = Layout { frame, action: None, dividers: Vec::new(), sections: [None; 4] };
    if view != View::Canvas {
        let height = POPUP_ACTION_HEIGHT.min(body.height * 0.20);
        let width = 100.0_f32.min(body.width);
        out.action = Some(Rect::new(body.right() - width, body.y, width, height));
        body.y += height;
        body.height -= height;
    }
    if let View::Compact(section) = view {
        if visible.contains(section) {
            out.set(section, body);
        }
        return out;
    }

    let notes = visible.contains(Section::Notes);
    let weather = visible.contains(Section::Weather);
    let system = visible.contains(Section::System);
    let power = visible.contains(Section::Power);
    let left = weather || system || power;
    let mut content = body;
    if left && notes {
        content.width = body.width * 0.62;
        let seam = content.right();
        out.dividers.push(Rect::new(seam, body.y, 1.0, body.height));
        let x = (seam + pad).min(body.right());
        out.set(Section::Notes, Rect::new(x, body.y, body.right() - x, body.height));
        content.width = (content.width - pad).max(0.0);
    } else if notes {
        out.set(Section::Notes, body);
    }

    let telemetry = system || power;
    let strip_h = TELEMETRY_HEIGHT.min(content.height * 0.45);
    let split = content.bottom() - strip_h;
    if weather {
        let height = if telemetry { (split - content.y - pad).max(0.0) } else { content.height };
        out.set(Section::Weather, Rect::new(content.x, content.y, content.width, height));
    }
    if telemetry {
        let (y, h) = if weather {
            out.dividers.push(Rect::new(content.x, split, content.width, 1.0));
            (split + pad.min(strip_h), (strip_h - pad).max(0.0))
        } else {
            (content.y, content.height)
        };
        if system && power {
            let mid = content.x + content.width * 0.60;
            let gap = pad.min(content.width * 0.20);
            out.set(Section::System, Rect::new(content.x, y, mid - content.x - gap, h));
            out.dividers.push(Rect::new(mid, y, 1.0, h));
            out.set(Section::Power, Rect::new(mid + gap, y, content.right() - mid - gap, h));
        } else {
            let section = if system { Section::System } else { Section::Power };
            out.set(section, Rect::new(content.x, y, content.width, h));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections(items: &[Section]) -> Sections {
        let mut sections = Sections::default();
        for &section in items {
            sections.insert(section);
        }
        sections
    }

    #[test]
    fn minimum_only_applies_when_work_area_can_fit_it() {
        assert_eq!(View::Canvas.fit(Size::new(20.0, 20.0), PREFERRED_SIZE), MIN_SIZE);
        let available = Size::new(520.0, 205.0);
        let size = View::Canvas.fit(PREFERRED_SIZE, available);
        assert_eq!(size, available);
        let layout = layout(size, View::Canvas, sections(&Section::ALL));
        let weather = layout.section(Section::Weather).unwrap();
        let notes = layout.section(Section::Notes).unwrap();
        let power = layout.section(Section::Power).unwrap();
        assert!(weather.right() < notes.x && weather.bottom() < power.y);
        assert!(notes.bottom() <= layout.frame.bottom());
    }

    #[test]
    fn compact_only_exposes_selected_section_and_expanded_keeps_disabled_sections_hidden() {
        let enabled = sections(&[Section::System, Section::Notes]);
        let compact = layout(SHORT_SIZE, View::Compact(Section::System), enabled);
        assert!(compact.action.is_some());
        assert!(compact.section(Section::System).is_some());
        assert!(compact.section(Section::Notes).is_none());
        let expanded = layout(PREFERRED_SIZE, View::Expanded, enabled);
        assert!(expanded.section(Section::Notes).is_some());
        assert!(expanded.section(Section::Power).is_none());
    }
}
