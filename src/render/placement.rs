//! Port of AetherEngine's `ObjectAudioPlacement` and `ObjectAudioGainSnapshot`.

use super::layout::{ElementState, Layout, MetadataUpdate, Role, Speaker};
use super::panner::AllocentricPanner;

#[derive(Default, Clone)]
pub struct GainSnapshot {
    pub layout_gains: Vec<f32>,
    pub positions: Vec<Option<[f32; 3]>>,
    pub gains: Vec<f32>,
}

impl GainSnapshot {
    fn resize(&mut self, elements: usize, channels: usize) {
        if self.layout_gains.len() != elements * channels { self.layout_gains = vec![0.0; elements * channels]; }
        if self.positions.len() != elements {
            self.positions = vec![None; elements];
            self.gains = vec![0.0; elements];
        }
    }
}

pub struct Placement {
    pub layout: Layout,
    pub roles: Vec<Role>,
    panner: AllocentricPanner,
    current: Vec<Vec<f32>>,
    object_states: Vec<Option<ElementState>>,
}

impl Placement {
    pub fn new(layout: Layout, roles: Vec<Role>) -> Self {
        let n = roles.len();
        let mut p = Placement {
            layout, panner: AllocentricPanner::new(layout),
            current: vec![vec![0.0; layout.channel_count()]; n],
            object_states: vec![None; n], roles,
        };
        for index in 0..n {
            if p.roles[index] != Role::Object {
                let role = p.roles[index];
                let mut g = std::mem::take(&mut p.current[index]);
                p.static_gains(role, ElementState::default(), &mut g);
                p.current[index] = g;
            }
        }
        p
    }

    pub fn reset(&mut self) {
        for index in 0..self.roles.len() {
            self.object_states[index] = None;
            if self.roles[index] == Role::Object {
                for c in self.current[index].iter_mut() { *c = 0.0; }
            } else {
                let role = self.roles[index];
                let mut g = std::mem::take(&mut self.current[index]);
                self.static_gains(role, ElementState::default(), &mut g);
                self.current[index] = g;
            }
        }
    }

    pub fn apply(&mut self, updates: &[MetadataUpdate]) {
        for u in updates { self.apply_one(u); }
    }

    pub fn snapshot(&self, s: &mut GainSnapshot) {
        let channels = self.layout.channel_count();
        s.resize(self.roles.len(), channels);
        for index in 0..self.roles.len() {
            let row = index * channels;
            for c in 0..channels { s.layout_gains[row + c] = self.current[index][c]; }
            match self.roles[index] {
                Role::Object => {
                    s.positions[index] = self.object_states[index].map(|st| st.position);
                    s.gains[index] = self.object_states[index].map(|st| st.gain).unwrap_or(0.0);
                }
                Role::Bed(sp) => { s.positions[index] = Some(sp.position()); s.gains[index] = 1.0; }
                Role::Fixed(p) => { s.positions[index] = Some(p); s.gains[index] = 1.0; }
                Role::Lfe => { s.positions[index] = None; s.gains[index] = 0.0; }
            }
        }
    }

    fn apply_one(&mut self, update: &MetadataUpdate) {
        let count = update.states.len().min(self.roles.len());
        for index in 0..count {
            let Some(state) = update.states[index] else { continue };
            match self.roles[index] {
                Role::Object => {
                    self.object_states[index] = Some(state);
                    self.panner.point_gains(state.position, &mut self.current[index]);
                    if state.gain != 1.0 { for c in self.current[index].iter_mut() { *c *= state.gain; } }
                }
                role => {
                    let mut g = std::mem::take(&mut self.current[index]);
                    self.static_gains(role, state, &mut g);
                    self.current[index] = g;
                }
            }
        }
    }

    fn static_gains(&self, role: Role, state: ElementState, gains: &mut Vec<f32>) {
        let n = self.layout.channel_count();
        if gains.len() != n { *gains = vec![0.0; n]; }
        match role {
            Role::Lfe => {
                for g in gains.iter_mut() { *g = 0.0; }
                gains[self.layout.lfe_index()] = state.gain;
            }
            Role::Bed(speaker) => {
                let direct = self.layout.speakers().iter().position(|s| *s == speaker)
                    .or_else(|| downmix_target(speaker, self.layout));
                if let Some(direct) = direct {
                    for g in gains.iter_mut() { *g = 0.0; }
                    gains[direct] = state.gain;
                } else {
                    self.panner.point_gains(speaker.position(), gains);
                    if state.gain != 1.0 { for g in gains.iter_mut() { *g *= state.gain; } }
                }
            }
            Role::Fixed(p) => {
                self.panner.point_gains(p, gains);
                if state.gain != 1.0 { for g in gains.iter_mut() { *g *= state.gain; } }
            }
            Role::Object => {}
        }
    }
}

/// `ObjectAudioPlacement.downmixTarget`.
pub fn downmix_target(speaker: Speaker, layout: Layout) -> Option<usize> {
    let sp = layout.speakers();
    let find = |s: Speaker| sp.iter().position(|x| *x == s);
    match speaker {
        Speaker::SideLeft | Speaker::RearLeft => find(Speaker::SurroundLeft),
        Speaker::SideRight | Speaker::RearRight => find(Speaker::SurroundRight),
        Speaker::SurroundLeft => find(Speaker::SideLeft),
        Speaker::SurroundRight => find(Speaker::SideRight),
        _ => None,
    }
}
