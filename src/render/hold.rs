//! Port of AetherEngine's `ObjectMetadataHold`: holds the blocks between a reset and the first
//! object metadata, then releases them with that metadata's first state applied at frame 0.

use super::layout::{DecodedBlock, ElementState, MetadataUpdate, Role};
use super::trace;
use std::collections::VecDeque;

pub struct MetadataHold {
    armed: bool,
    generation: Option<i64>,
    held: Vec<DecodedBlock>,
    held_frames: usize,
    released: VecDeque<DecodedBlock>,
}

impl MetadataHold {
    pub const MAX_HELD_FRAMES: usize = 4_800;

    pub fn new() -> Self {
        MetadataHold { armed: true, generation: None, held: Vec::new(), held_frames: 0, released: VecDeque::new() }
    }

    pub fn arm(&mut self) {
        self.armed = true;
        self.held.clear();
        self.held_frames = 0;
        self.released.clear();
    }

    pub fn admit(&mut self, block: DecodedBlock, first_states: Option<Vec<Option<ElementState>>>) -> Option<DecodedBlock> {
        if let Some(g) = self.generation {
            if g != block.configuration_generation {
                trace::log(|| format!("hold generation {} -> {}", g, block.configuration_generation));
                self.release_held();
                self.armed = true;
            }
        }
        self.generation = Some(block.configuration_generation);
        if !self.armed {
            if self.released.is_empty() { return Some(block); }
            self.released.push_back(block);
            return None;
        }
        let has_objects = block.roles.contains(&Role::Object);
        self.held_frames += block.frame_count;
        self.held.push(block);
        if has_objects && first_states.is_some() {
            self.held[0].updates.insert(0, MetadataUpdate { frame_offset: 0, states: first_states.unwrap() });
            self.armed = false;
            trace::log(|| format!("hold release metadata held={}", self.held.len()));
            self.release_held();
        } else if !has_objects || self.held_frames > Self::MAX_HELD_FRAMES {
            self.armed = false;
            trace::log(|| format!("hold release {} held={}", if has_objects { "max" } else { "noobjects" }, self.held.len()));
            self.release_held();
        }
        None
    }

    pub fn release_all(&mut self) {
        if self.held.is_empty() { return; }
        self.armed = false;
        trace::log(|| format!("hold releaseAll held={}", self.held.len()));
        self.release_held();
    }

    pub fn next_released(&mut self) -> Option<DecodedBlock> { self.released.pop_front() }

    fn release_held(&mut self) {
        self.released.extend(self.held.drain(..));
        self.held_frames = 0;
    }
}
