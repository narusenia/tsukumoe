// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The pose: parts in a group are mutually exclusive, and the one that is
//! not shown fades away.

use tsukumoe_core::tmod::PlaybackData;

/// Below this a part counts as hidden by a motion.
const VISIBLE: f32 = 0.001;

pub struct PosePlayer {
    /// One opacity per pose entry (the entry's position in `pose_entries`).
    opacity: Vec<f64>,
    /// The shown entry of each group, as a position inside the group.
    selected: Vec<usize>,
}

impl PosePlayer {
    /// Initializes each pose group from the model's initial `part_opacity`:
    /// the first part with opacity above [`VISIBLE`] (falling back to entry 0)
    /// starts shown and the rest hidden.
    pub fn new(pb: &PlaybackData, part_opacity: &[f32]) -> Self {
        let mut opacity = vec![0.0; pb.pose_entries.len()];
        let mut selected = Vec::new();
        for pose in pb.pose.iter() {
            for g in pb.pose_groups_of(pose) {
                let entries = pb.group_entries(g);
                let initial = entries
                    .iter()
                    .position(|e| {
                        part_opacity
                            .get(e.part as usize)
                            .is_some_and(|&o| o > VISIBLE)
                    })
                    .unwrap_or(0);
                if !entries.is_empty() {
                    opacity[g.entry_start as usize + initial] = 1.0;
                }
                selected.push(initial);
            }
        }
        Self { opacity, selected }
    }

    /// Writes the opacity of every part of the pose (and its linked parts)
    /// into `parts`, after the motions have been applied.
    ///
    /// A motion that drives a part's opacity above 0.001 shows that part (the
    /// most visible one when several do); a group with no such part keeps
    /// what it shows. The shown part fades in linearly over the pose's fade
    /// time while the outgoing part follows a complementary curve so
    /// source-over compositing stays nearly opaque throughout the swap.
    pub fn update(&mut self, pb: &PlaybackData, dt: f64, parts: &mut [f32], driven: &[bool]) {
        let Some(pose) = pb.pose.first() else { return };
        let step = if pose.fade_in > 0.0 {
            dt / f64::from(pose.fade_in)
        } else {
            1.0
        };
        for (gi, g) in pb.pose_groups_of(pose).iter().enumerate() {
            let entries = pb.group_entries(g);
            if entries.is_empty() {
                continue;
            }
            let mut best: Option<(usize, f32)> = None;
            for (k, e) in entries.iter().enumerate() {
                let v = parts[e.part as usize];
                if driven[e.part as usize] && v > VISIBLE && best.is_none_or(|(_, b)| v > b) {
                    best = Some((k, v));
                }
            }
            if let Some((k, _)) = best {
                self.selected[gi] = k;
            }
            let sel = self.selected[gi];
            let sel_slot = &mut self.opacity[g.entry_start as usize + sel];
            let front = (*sel_slot + step).min(1.0);
            *sel_slot = front;
            // Complementary fade-out curve: keeps combined source-over alpha
            // `front + back * (1 - front) >= 0.95` instead of dipping to 0.75.
            const PHI: f64 = 0.9;
            let back_cap = if front >= 1.0 {
                0.0
            } else {
                ((1.0 - front) / (1.0 - PHI * front)).clamp(0.0, 1.0)
            };
            for (k, e) in entries.iter().enumerate() {
                let o = &mut self.opacity[g.entry_start as usize + k];
                if k != sel {
                    *o = (*o).min(back_cap);
                }
                let v = *o as f32;
                parts[e.part as usize] = v;
                for &linked in pb.entry_links(e) {
                    parts[linked as usize] = v;
                }
            }
        }
    }
}
