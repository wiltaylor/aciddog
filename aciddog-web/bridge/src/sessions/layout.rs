//! Per-tab split-tree layout. Pure data + operations, no locks or I/O; the
//! serialized shape is the wire contract with the frontend
//! (`src/state/layout.ts` mirrors these semantics).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Row,
    Col,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum LayoutNode {
    Leaf {
        pane_id: String,
    },
    Split {
        /// Server-assigned stable id so ratio updates address a split even
        /// while the surrounding tree changes.
        id: u64,
        dir: Direction,
        ratio: f32,
        a: Box<LayoutNode>,
        b: Box<LayoutNode>,
    },
}

pub const MIN_RATIO: f32 = 0.1;
pub const MAX_RATIO: f32 = 0.9;

impl LayoutNode {
    pub fn leaf(pane_id: impl Into<String>) -> LayoutNode {
        LayoutNode::Leaf {
            pane_id: pane_id.into(),
        }
    }

    /// Replace the leaf `at` with a split holding it and `new_pane` (placed on
    /// the `pos` side). Returns the tree unchanged (as Err) if `at` is absent.
    pub fn insert(
        self,
        at: &str,
        new_pane: &str,
        dir: Direction,
        pos: Position,
        split_id: u64,
    ) -> Result<LayoutNode, LayoutNode> {
        match self {
            LayoutNode::Leaf { ref pane_id } if pane_id == at => {
                let existing = self;
                let fresh = LayoutNode::leaf(new_pane);
                let (a, b) = match pos {
                    Position::Before => (fresh, existing),
                    Position::After => (existing, fresh),
                };
                Ok(LayoutNode::Split {
                    id: split_id,
                    dir,
                    ratio: 0.5,
                    a: Box::new(a),
                    b: Box::new(b),
                })
            }
            LayoutNode::Leaf { .. } => Err(self),
            LayoutNode::Split {
                id,
                dir: d,
                ratio,
                a,
                b,
            } => match a.insert(at, new_pane, dir, pos, split_id) {
                Ok(a) => Ok(LayoutNode::Split {
                    id,
                    dir: d,
                    ratio,
                    a: Box::new(a),
                    b,
                }),
                Err(a) => match b.insert(at, new_pane, dir, pos, split_id) {
                    Ok(b) => Ok(LayoutNode::Split {
                        id,
                        dir: d,
                        ratio,
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                    Err(b) => Err(LayoutNode::Split {
                        id,
                        dir: d,
                        ratio,
                        a: Box::new(a),
                        b: Box::new(b),
                    }),
                },
            },
        }
    }

    /// Remove the leaf for `pane_id`. The sibling subtree replaces the parent
    /// split; removing the root leaf yields `None`. The bool reports whether
    /// anything was removed.
    pub fn remove(self, pane_id: &str) -> (Option<LayoutNode>, bool) {
        match self {
            LayoutNode::Leaf { pane_id: ref p } if p == pane_id => (None, true),
            LayoutNode::Leaf { .. } => (Some(self), false),
            LayoutNode::Split {
                id,
                dir,
                ratio,
                a,
                b,
            } => {
                let (a, removed) = a.remove(pane_id);
                if removed {
                    return match a {
                        Some(a) => (
                            Some(LayoutNode::Split {
                                id,
                                dir,
                                ratio,
                                a: Box::new(a),
                                b,
                            }),
                            true,
                        ),
                        None => (Some(*b), true),
                    };
                }
                let a = a.expect("subtree unchanged when nothing was removed");
                let (b, removed) = b.remove(pane_id);
                match b {
                    Some(b) => (
                        Some(LayoutNode::Split {
                            id,
                            dir,
                            ratio,
                            a: Box::new(a),
                            b: Box::new(b),
                        }),
                        removed,
                    ),
                    None => (Some(a), true),
                }
            }
        }
    }

    /// Set a split's ratio (clamped). Returns false when the id is unknown.
    pub fn set_ratio(&mut self, split_id: u64, new_ratio: f32) -> bool {
        match self {
            LayoutNode::Leaf { .. } => false,
            LayoutNode::Split {
                id, ratio, a, b, ..
            } => {
                if *id == split_id {
                    *ratio = new_ratio.clamp(MIN_RATIO, MAX_RATIO);
                    true
                } else {
                    a.set_ratio(split_id, new_ratio) || b.set_ratio(split_id, new_ratio)
                }
            }
        }
    }

    /// Leaf pane ids, depth-first (a before b).
    pub fn leaves(&self) -> Vec<&str> {
        match self {
            LayoutNode::Leaf { pane_id } => vec![pane_id.as_str()],
            LayoutNode::Split { a, b, .. } => {
                let mut out = a.leaves();
                out.extend(b.leaves());
                out
            }
        }
    }

    /// The nearest leaf in the sibling subtree of `pane_id`'s parent split —
    /// the natural focus target after closing that pane.
    pub fn neighbor_of(&self, pane_id: &str) -> Option<&str> {
        match self {
            LayoutNode::Leaf { .. } => None,
            LayoutNode::Split { a, b, .. } => {
                if matches!(&**a, LayoutNode::Leaf { pane_id: p } if p == pane_id) {
                    return b.leaves().first().copied();
                }
                if matches!(&**b, LayoutNode::Leaf { pane_id: p } if p == pane_id) {
                    return a.leaves().first().copied();
                }
                a.neighbor_of(pane_id).or_else(|| b.neighbor_of(pane_id))
            }
        }
    }

    pub fn contains(&self, pane_id: &str) -> bool {
        match self {
            LayoutNode::Leaf { pane_id: p } => p == pane_id,
            LayoutNode::Split { a, b, .. } => a.contains(pane_id) || b.contains(pane_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree_two() -> LayoutNode {
        // [p1 | p2] with split id 1
        LayoutNode::leaf("p1")
            .insert("p1", "p2", Direction::Row, Position::After, 1)
            .unwrap()
    }

    #[test]
    fn insert_after_and_before() {
        let t = tree_two();
        assert_eq!(t.leaves(), vec!["p1", "p2"]);

        let t = t
            .insert("p1", "p3", Direction::Col, Position::Before, 2)
            .unwrap();
        // p3 stacked before p1, all still present, order reflects placement
        assert_eq!(t.leaves(), vec!["p3", "p1", "p2"]);
    }

    #[test]
    fn insert_unknown_target_returns_tree_unchanged() {
        let t = tree_two();
        let before = t.clone();
        let out = t.insert("nope", "p3", Direction::Row, Position::After, 2);
        assert_eq!(out, Err(before));
    }

    #[test]
    fn remove_collapses_parent_split() {
        let t = tree_two()
            .insert("p2", "p3", Direction::Col, Position::After, 2)
            .unwrap();
        let (t, removed) = t.remove("p2");
        assert!(removed);
        let t = t.unwrap();
        // p2's parent split collapsed to the p3 leaf; outer split intact.
        assert_eq!(t.leaves(), vec!["p1", "p3"]);
        assert!(matches!(t, LayoutNode::Split { id: 1, .. }));
    }

    #[test]
    fn remove_root_leaf_empties_the_tree() {
        let (t, removed) = LayoutNode::leaf("p1").remove("p1");
        assert!(removed);
        assert!(t.is_none());
    }

    #[test]
    fn remove_unknown_pane_is_a_noop() {
        let t = tree_two();
        let before = t.clone();
        let (t, removed) = t.remove("nope");
        assert!(!removed);
        assert_eq!(t.unwrap(), before);
    }

    #[test]
    fn set_ratio_clamps_and_targets_by_id() {
        let mut t = tree_two()
            .insert("p2", "p3", Direction::Col, Position::After, 2)
            .unwrap();
        assert!(t.set_ratio(2, 0.99));
        assert!(t.set_ratio(1, 0.25));
        assert!(!t.set_ratio(7, 0.5));
        let LayoutNode::Split { ratio, b, .. } = &t else {
            panic!("root should be a split");
        };
        assert_eq!(*ratio, 0.25);
        let LayoutNode::Split { ratio, .. } = &**b else {
            panic!("inner should be a split");
        };
        assert_eq!(*ratio, MAX_RATIO);
    }

    #[test]
    fn neighbor_prefers_the_sibling_subtree() {
        let t = tree_two()
            .insert("p2", "p3", Direction::Col, Position::After, 2)
            .unwrap();
        assert_eq!(t.neighbor_of("p1"), Some("p2"));
        assert_eq!(t.neighbor_of("p2"), Some("p3"));
        assert_eq!(t.neighbor_of("p3"), Some("p2"));
        assert_eq!(t.neighbor_of("nope"), None);
    }

    #[test]
    fn serialized_shape_matches_the_wire_contract() {
        let t = tree_two();
        let v = serde_json::to_value(&t).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "type": "split", "id": 1, "dir": "row", "ratio": 0.5,
                "a": { "type": "leaf", "pane_id": "p1" },
                "b": { "type": "leaf", "pane_id": "p2" },
            })
        );
    }
}
