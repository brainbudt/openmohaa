/// Reference-counted area portals, independent of the immutable collision map.
pub struct AreaPortals {
    edges: Vec<i64>,
    components: Vec<usize>,
    dirty: bool,
}

impl AreaPortals {
    pub fn new(num_areas: usize) -> Self {
        Self {
            edges: vec![0; num_areas * num_areas],
            components: (0..num_areas).collect(),
            dirty: false,
        }
    }

    pub fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        let (a, b) = (area1 as usize, area2 as usize);
        let count = self.components.len();
        if a >= count || b >= count || a == b {
            return;
        }
        let edge = &mut self.edges[a * count + b];
        let was_open = *edge > 0;
        *edge += if open { 1 } else { -1 };
        let references = *edge;
        self.edges[b * count + a] = references;
        self.dirty |= was_open != (references > 0);
    }

    pub fn areas_connected(&mut self, area1: i32, area2: i32) -> bool {
        let (a, b) = (area1 as usize, area2 as usize);
        if a >= self.components.len() || b >= self.components.len() {
            return false;
        }
        if self.dirty {
            self.flood();
        }
        self.components[a] == self.components[b]
    }

    pub fn reset(&mut self) {
        self.edges.fill(0);
        for (area, component) in self.components.iter_mut().enumerate() {
            *component = area;
        }
        self.dirty = false;
    }

    fn flood(&mut self) {
        self.components.fill(usize::MAX);
        let count = self.components.len();
        let mut pending = Vec::new();
        for root in 0..count {
            if self.components[root] != usize::MAX {
                continue;
            }
            self.components[root] = root;
            pending.push(root);
            while let Some(area) = pending.pop() {
                for (neighbor, &edge) in self.edges[area * count..(area + 1) * count]
                    .iter()
                    .enumerate()
                {
                    if edge > 0 && self.components[neighbor] == usize::MAX {
                        self.components[neighbor] = root;
                        pending.push(neighbor);
                    }
                }
            }
        }
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::AreaPortals;

    #[test]
    fn only_open_edge_transitions_invalidate_components() {
        let mut portals = AreaPortals::new(2);
        portals.adjust_area_portal_state(0, 1, false);
        portals.adjust_area_portal_state(0, 1, true);
        assert!(!portals.dirty);
        portals.adjust_area_portal_state(0, 1, true);
        assert!(portals.dirty);
        assert!(portals.areas_connected(0, 1));
        assert!(!portals.dirty);
        portals.adjust_area_portal_state(1, 0, true);
        portals.adjust_area_portal_state(1, 0, false);
        assert!(!portals.dirty);
        portals.adjust_area_portal_state(1, 0, false);
        assert!(portals.dirty);
        assert!(!portals.areas_connected(0, 1));
    }
}
