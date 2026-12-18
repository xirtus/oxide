// SPDX-License-Identifier: MPL-2.0
//! MST `Level_Manager` (`32` skills + RichCurve attribute scaling), `UnlockSystem` DAG, and
//! `DatabankJournal` discovery registry for `oxide-mst`.
//!
//! Reads skill catalogs and decoded Unreal `FRichCurve` assets (`DA_SkillAttributeScalingDefault`,
//! `DA_Attribute_Point_Value_Base`) directly from [`MstRegistry`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use bevy_ecs::prelude::{Component, Resource};
use serde::{Deserialize, Serialize};

use crate::data::{CurveKey, MstRegistry};
use crate::ids::{BuildableId, CropId, FishId, ItemId, MstError, RecipeId, SkillId, WaterId};

/// Built-in RichCurve name for skill attribute scaling (`10` keys across channels `0..=4`).
pub const CURVE_SKILL_ATTRIBUTE_SCALING_DEFAULT: &str = "DA_SkillAttributeScalingDefault";
/// Built-in RichCurve name for attribute point spending (`16` keys across channels `0..=7`).
pub const CURVE_ATTRIBUTE_POINT_VALUE_BASE: &str = "DA_Attribute_Point_Value_Base";

/// Expected count of skills in `Tags_LevelManager.ini`.
pub const EXPECTED_SKILL_COUNT: usize = 32;
/// Default starting unlock points (`AC_PS_LevelManager_Abstract`).
pub const DEFAULT_UNLOCK_POINTS: u32 = 2;
/// Default maximum skill level (`AC_PS_LevelManager_Abstract`).
pub const DEFAULT_MAX_LEVEL: u32 = 100;
/// Default maximum assigned attribute points per attribute (`AC_CH_Attribute_Manager_Base`).
pub const DEFAULT_MAX_ASSIGNED_ATTRIBUTE_POINTS: u32 = 100;
/// Default currencies granted on each skill level-up.
pub const SKILL_POINTS_PER_LEVEL: u32 = 1;
pub const ATTRIBUTE_POINTS_PER_LEVEL: u32 = 1;
pub const UNLOCK_POINTS_PER_LEVEL: u32 = 1;

/// Evaluate a piecewise-linear Unreal RichCurve on `channel` at parameter `t`.
///
/// Matches UE `FRichCurve` default constant endpoint clamping:
/// - Returns `0.0` if `keys` has no points for `channel` or `t` is `NaN`.
/// - Clamps `t <= min_time` to the earliest key's value and `t >= max_time` to the latest.
/// - Linearly interpolates between bracketing keys sorted by `time`.
#[must_use]
pub fn eval_curve(keys: &[CurveKey], channel: u32, t: f32) -> f32 {
    if t.is_nan() {
        return 0.0;
    }

    let mut pts: Vec<(f32, f32)> = keys
        .iter()
        .filter(|k| k.channel == channel && k.time.is_finite() && k.value.is_finite())
        .map(|k| (k.time, k.value))
        .collect();

    if pts.is_empty() {
        return 0.0;
    }

    pts.sort_by(|a, b| a.0.total_cmp(&b.0));

    if t <= pts[0].0 {
        return pts[0].1;
    }
    let last = pts[pts.len() - 1];
    if t >= last.0 {
        return last.1;
    }

    for pair in pts.windows(2) {
        let (t0, v0) = pair[0];
        let (t1, v1) = pair[1];
        if t <= t1 {
            let span = t1 - t0;
            if span.abs() <= f32::EPSILON {
                return v1;
            }
            let alpha = (t - t0) / span;
            return v0 + (v1 - v0) * alpha;
        }
    }

    last.1
}

/// Evaluate a named RichCurve stored in [`MstRegistry::curves`].
pub fn eval_registry_curve(
    registry: &MstRegistry,
    curve_name: &str,
    channel: u32,
    t: f32,
) -> Result<f32, MstError> {
    let keys = registry
        .curves
        .get(curve_name)
        .ok_or_else(|| MstError::UnknownId {
            kind: "curve",
            key: curve_name.to_string(),
        })?;
    if !keys.iter().any(|k| k.channel == channel) {
        return Err(MstError::UnknownId {
            kind: "curve_channel",
            key: format!("{curve_name}:{channel}"),
        });
    }
    Ok(eval_curve(keys, channel, t))
}

/// Compute XP required to advance from `level` to `level + 1` using
/// `DA_SkillAttributeScalingDefault` channels `2` (base `100.0`) and `3` (`0.0..=1000.0`).
#[must_use]
pub fn xp_for_next_level(level: u32, max_level: u32, registry: &MstRegistry) -> f32 {
    let keys = registry
        .curves
        .get(CURVE_SKILL_ATTRIBUTE_SCALING_DEFAULT)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let norm = (level as f32 / max_level.max(1) as f32).clamp(0.0, 1.0);
    let base = eval_curve(keys, 2, 1.0);
    let scaled = eval_curve(keys, 3, norm);
    (base + scaled).max(1.0)
}

/// Per-skill level and XP accumulator indexed by [`SkillId`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillState {
    pub level: u32,
    pub xp: f32,
    pub total_xp: f32,
}

impl Default for SkillState {
    fn default() -> Self {
        Self {
            level: 1,
            xp: 0.0,
            total_xp: 0.0,
        }
    }
}

/// Outcome returned by [`PlayerProgression::add_xp`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct XpGrantOutcome {
    pub skill: SkillId,
    pub xp_added: f32,
    pub old_level: u32,
    pub new_level: u32,
    pub levels_gained: u32,
    pub skill_points_awarded: u32,
    pub attribute_points_awarded: u32,
    pub unlock_points_awarded: u32,
}

/// Owner-only replicated progression, attribute spending, and recipe/buildable unlock state
/// (`AC_PS_LevelManager_Abstract`).
#[derive(Component, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerProgression {
    /// Tech-tree unlock currency (starts at `2`).
    pub unlock_points: u32,
    /// Direct skill upgrade currency.
    pub skill_points: u32,
    /// Attribute allocation currency (`DA_Attribute_Point_Value_Base`).
    pub attribute_points: u32,
    /// Maximum reachable skill level (default `100`).
    pub max_level: u32,
    /// Maximum assignable points per attribute channel (default `100`).
    pub max_assigned_attribute_points: u32,
    /// Per-skill state indexed by [`SkillId::as_usize`].
    pub skills: Vec<SkillState>,
    /// Points assigned to each attribute channel (`0..=7`).
    pub assigned_attributes: BTreeMap<u32, u32>,
    /// Unlocked node IDs from [`UnlockDag`].
    pub unlocked_nodes: BTreeSet<u32>,
    /// Unlocked recipes granted via [`UnlockDag`].
    pub unlocked_recipes: BTreeSet<RecipeId>,
    /// Unlocked buildables granted via [`UnlockDag`].
    pub unlocked_buildables: BTreeSet<BuildableId>,
}

impl Default for PlayerProgression {
    fn default() -> Self {
        Self {
            unlock_points: DEFAULT_UNLOCK_POINTS,
            skill_points: 0,
            attribute_points: 0,
            max_level: DEFAULT_MAX_LEVEL,
            max_assigned_attribute_points: DEFAULT_MAX_ASSIGNED_ATTRIBUTE_POINTS,
            skills: vec![SkillState::default(); EXPECTED_SKILL_COUNT],
            assigned_attributes: BTreeMap::new(),
            unlocked_nodes: BTreeSet::new(),
            unlocked_recipes: BTreeSet::new(),
            unlocked_buildables: BTreeSet::new(),
        }
    }
}

impl PlayerProgression {
    /// Construct progression sized to all skills in `registry` (`32` skills).
    #[must_use]
    pub fn new(registry: &MstRegistry) -> Self {
        Self {
            skills: vec![SkillState::default(); registry.skills.len()],
            ..Self::default()
        }
    }

    /// Read a skill's current state, returning `None` if `skill` is out of bounds.
    #[inline]
    #[must_use]
    pub fn skill_state(&self, skill: SkillId) -> Option<SkillState> {
        self.skills.get(skill.as_usize()).copied()
    }

    /// Read a skill's current level (`1` if valid/uninitialized).
    #[inline]
    #[must_use]
    pub fn skill_level(&self, skill: SkillId) -> u32 {
        self.skills.get(skill.as_usize()).map_or(0, |s| s.level)
    }

    /// Grant `amount` XP to `skill`, advancing through curve-backed XP thresholds and awarding
    /// `skill_points`, `attribute_points`, and `unlock_points` for each level gained.
    pub fn add_xp(
        &mut self,
        skill: SkillId,
        amount: f32,
        registry: &MstRegistry,
    ) -> Result<XpGrantOutcome, MstError> {
        if !skill.is_valid() || skill.as_usize() >= registry.skills.len() {
            return Err(MstError::UnknownId {
                kind: "skill",
                key: skill.0.to_string(),
            });
        }
        if !amount.is_finite() || amount < 0.0 {
            return Err(MstError::RuleViolation(format!(
                "XP grant must be finite and non-negative, got {amount}"
            )));
        }

        if self.skills.len() < registry.skills.len() {
            self.skills.resize(registry.skills.len(), SkillState::default());
        }

        let idx = skill.as_usize();
        let old_level = self.skills[idx].level;
        self.skills[idx].total_xp += amount;

        let mut levels_gained = 0u32;
        if self.skills[idx].level < self.max_level {
            self.skills[idx].xp += amount;
            while self.skills[idx].level < self.max_level {
                let threshold = xp_for_next_level(self.skills[idx].level, self.max_level, registry);
                if self.skills[idx].xp + 1e-5 >= threshold {
                    self.skills[idx].xp = (self.skills[idx].xp - threshold).max(0.0);
                    self.skills[idx].level += 1;
                    levels_gained += 1;
                } else {
                    break;
                }
            }
            if self.skills[idx].level >= self.max_level {
                self.skills[idx].xp = 0.0;
            }
        }

        let skill_points_awarded = levels_gained.saturating_mul(SKILL_POINTS_PER_LEVEL);
        let attribute_points_awarded = levels_gained.saturating_mul(ATTRIBUTE_POINTS_PER_LEVEL);
        let unlock_points_awarded = levels_gained.saturating_mul(UNLOCK_POINTS_PER_LEVEL);

        self.skill_points = self.skill_points.saturating_add(skill_points_awarded);
        self.attribute_points = self.attribute_points.saturating_add(attribute_points_awarded);
        self.unlock_points = self.unlock_points.saturating_add(unlock_points_awarded);

        Ok(XpGrantOutcome {
            skill,
            xp_added: amount,
            old_level,
            new_level: self.skills[idx].level,
            levels_gained,
            skill_points_awarded,
            attribute_points_awarded,
            unlock_points_awarded,
        })
    }

    /// Spend `skill_points` directly to raise `skill` by `points` levels (clamped at `max_level`).
    pub fn spend_skill_points(
        &mut self,
        skill: SkillId,
        points: u32,
        registry: &MstRegistry,
    ) -> Result<u32, MstError> {
        if !skill.is_valid() || skill.as_usize() >= registry.skills.len() {
            return Err(MstError::UnknownId {
                kind: "skill",
                key: skill.0.to_string(),
            });
        }
        if points == 0 {
            return Err(MstError::RuleViolation(
                "points to spend must be > 0".to_string(),
            ));
        }
        if self.skill_points < points {
            return Err(MstError::RuleViolation(format!(
                "insufficient skill points: need {points}, have {}",
                self.skill_points
            )));
        }
        if self.skills.len() < registry.skills.len() {
            self.skills.resize(registry.skills.len(), SkillState::default());
        }
        let st = &mut self.skills[skill.as_usize()];
        let headroom = self.max_level.saturating_sub(st.level);
        if points > headroom {
            return Err(MstError::RuleViolation(format!(
                "cannot raise skill above max_level {} (headroom {headroom}, requested {points})",
                self.max_level
            )));
        }
        self.skill_points -= points;
        st.level += points;
        st.xp = 0.0;
        Ok(st.level)
    }

    /// Spend `points` attribute points on `attr_channel` and return the resulting cumulative bonus
    /// evaluated from `DA_Attribute_Point_Value_Base`.
    pub fn spend_attribute_points(
        &mut self,
        attr_channel: u32,
        points: u32,
        registry: &MstRegistry,
    ) -> Result<f32, MstError> {
        if points == 0 {
            return Err(MstError::RuleViolation(
                "attribute points to spend must be > 0".to_string(),
            ));
        }
        if self.attribute_points < points {
            return Err(MstError::RuleViolation(format!(
                "insufficient attribute points: need {points}, have {}",
                self.attribute_points
            )));
        }

        let keys = registry
            .curves
            .get(CURVE_ATTRIBUTE_POINT_VALUE_BASE)
            .ok_or_else(|| MstError::UnknownId {
                kind: "curve",
                key: CURVE_ATTRIBUTE_POINT_VALUE_BASE.to_string(),
            })?;
        if !keys.iter().any(|k| k.channel == attr_channel) {
            return Err(MstError::UnknownId {
                kind: "attribute_channel",
                key: attr_channel.to_string(),
            });
        }

        let current = self.assigned_attributes.get(&attr_channel).copied().unwrap_or(0);
        let new_total = current.saturating_add(points);
        if new_total > self.max_assigned_attribute_points {
            return Err(MstError::RuleViolation(format!(
                "attribute channel {attr_channel} would exceed max assigned points ({})",
                self.max_assigned_attribute_points
            )));
        }

        self.attribute_points -= points;
        self.assigned_attributes.insert(attr_channel, new_total);

        let t = (new_total as f32 / self.max_assigned_attribute_points.max(1) as f32).clamp(0.0, 1.0);
        Ok(eval_curve(keys, attr_channel, t))
    }

    /// Query the current cumulative bonus on `attr_channel` from `DA_Attribute_Point_Value_Base`.
    pub fn attribute_bonus(
        &self,
        attr_channel: u32,
        registry: &MstRegistry,
    ) -> Result<f32, MstError> {
        let assigned = self.assigned_attributes.get(&attr_channel).copied().unwrap_or(0);
        let t = (assigned as f32 / self.max_assigned_attribute_points.max(1) as f32).clamp(0.0, 1.0);
        eval_registry_curve(registry, CURVE_ATTRIBUTE_POINT_VALUE_BASE, attr_channel, t)
    }

    /// Evaluate `DA_SkillAttributeScalingDefault` for `skill` on `channel`.
    ///
    /// Channels whose key domain extends past `1.5` (e.g. `0..99`) use raw `level`; normalized
    /// `[0.0, 1.0]` channels use `level / max_level`.
    pub fn skill_attribute_scaling(
        &self,
        skill: SkillId,
        channel: u32,
        registry: &MstRegistry,
    ) -> Result<f32, MstError> {
        if !skill.is_valid() || skill.as_usize() >= registry.skills.len() {
            return Err(MstError::UnknownId {
                kind: "skill",
                key: skill.0.to_string(),
            });
        }
        let keys = registry
            .curves
            .get(CURVE_SKILL_ATTRIBUTE_SCALING_DEFAULT)
            .ok_or_else(|| MstError::UnknownId {
                kind: "curve",
                key: CURVE_SKILL_ATTRIBUTE_SCALING_DEFAULT.to_string(),
            })?;
        let mut max_time = f32::NEG_INFINITY;
        let mut found = false;
        for k in keys {
            if k.channel == channel {
                found = true;
                max_time = max_time.max(k.time);
            }
        }
        if !found {
            return Err(MstError::UnknownId {
                kind: "curve_channel",
                key: format!("{CURVE_SKILL_ATTRIBUTE_SCALING_DEFAULT}:{channel}"),
            });
        }
        let level = self.skill_level(skill) as f32;
        let t = if max_time > 1.5 {
            level
        } else {
            (level / self.max_level.max(1) as f32).clamp(0.0, 1.0)
        };
        Ok(eval_curve(keys, channel, t))
    }

    /// Total attribute points assigned across all channels.
    #[must_use]
    pub fn total_assigned_attribute_points(&self) -> u32 {
        self.assigned_attributes.values().copied().sum()
    }

    /// Attempt to unlock `node_id` in `dag`, validating DAG acyclicity, prerequisite nodes,
    /// optional skill level requirement, and `unlock_points` cost.
    pub fn try_unlock<'a>(
        &mut self,
        node_id: u32,
        dag: &'a UnlockDag,
    ) -> Result<&'a UnlockNode, MstError> {
        dag.validate()?;

        let node = dag.nodes.get(&node_id).ok_or_else(|| MstError::UnknownId {
            kind: "unlock_node",
            key: node_id.to_string(),
        })?;

        if self.unlocked_nodes.contains(&node_id) {
            return Err(MstError::RuleViolation(format!(
                "unlock node {} ({}) is already unlocked",
                node.id, node.name
            )));
        }

        for &prereq in &node.prerequisites {
            if !self.unlocked_nodes.contains(&prereq) {
                return Err(MstError::RuleViolation(format!(
                    "unlock node {} requires prerequisite node {prereq}",
                    node.id
                )));
            }
        }

        if let Some((skill, req_level)) = node.required_skill {
            let cur_level = self.skill_level(skill);
            if cur_level < req_level {
                return Err(MstError::RuleViolation(format!(
                    "unlock node {} requires skill {} level {req_level} (current {cur_level})",
                    node.id, skill.0
                )));
            }
        }

        if self.unlock_points < node.unlock_point_cost {
            return Err(MstError::RuleViolation(format!(
                "unlock node {} costs {} unlock points, player has {}",
                node.id, node.unlock_point_cost, self.unlock_points
            )));
        }

        self.unlock_points -= node.unlock_point_cost;
        self.unlocked_nodes.insert(node_id);
        for &r in &node.unlocked_recipes {
            if r.is_valid() {
                self.unlocked_recipes.insert(r);
            }
        }
        for &b in &node.unlocked_buildables {
            if b.is_valid() {
                self.unlocked_buildables.insert(b);
            }
        }

        Ok(node)
    }

    /// Check whether `node_id` can currently be unlocked without mutating state.
    #[must_use]
    pub fn can_unlock(&self, node_id: u32, dag: &UnlockDag) -> bool {
        if dag.validate().is_err() {
            return false;
        }
        let Some(node) = dag.nodes.get(&node_id) else {
            return false;
        };
        if self.unlocked_nodes.contains(&node_id) || self.unlock_points < node.unlock_point_cost {
            return false;
        }
        if node
            .prerequisites
            .iter()
            .any(|p| !self.unlocked_nodes.contains(p))
        {
            return false;
        }
        if let Some((skill, req_level)) = node.required_skill
            && self.skill_level(skill) < req_level
        {
            return false;
        }
        true
    }

    /// Whether an unlock node has been unlocked.
    #[inline]
    #[must_use]
    pub fn is_node_unlocked(&self, node_id: u32) -> bool {
        self.unlocked_nodes.contains(&node_id)
    }

    /// Whether `recipe` is unlocked via the tech tree or `known_by_default` in `registry`.
    #[inline]
    #[must_use]
    pub fn is_recipe_unlocked(&self, recipe: RecipeId) -> bool {
        self.unlocked_recipes.contains(&recipe)
    }

    /// Whether `buildable` has been unlocked.
    #[inline]
    #[must_use]
    pub fn is_buildable_unlocked(&self, buildable: BuildableId) -> bool {
        self.unlocked_buildables.contains(&buildable)
    }
}

/// One node in the MST progression unlock DAG.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlockNode {
    pub id: u32,
    pub name: String,
    pub prerequisites: Vec<u32>,
    pub unlock_point_cost: u32,
    pub required_skill: Option<(SkillId, u32)>,
    pub unlocked_recipes: Vec<RecipeId>,
    pub unlocked_buildables: Vec<BuildableId>,
}

/// Cycle-free tech/recipe/buildable unlock Directed Acyclic Graph (`Resource`).
#[derive(Resource, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlockDag {
    pub nodes: BTreeMap<u32, UnlockNode>,
}

impl UnlockDag {
    /// Create an empty unlock DAG.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert an [`UnlockNode`], rejecting duplicate IDs, self-edges, or cycles.
    pub fn add_node(&mut self, node: UnlockNode) -> Result<(), MstError> {
        if self.nodes.contains_key(&node.id) {
            return Err(MstError::RuleViolation(format!(
                "duplicate UnlockNode id {}",
                node.id
            )));
        }
        if node.prerequisites.contains(&node.id) {
            return Err(MstError::RuleViolation(format!(
                "UnlockNode {} cannot depend on itself",
                node.id
            )));
        }

        let id = node.id;
        self.nodes.insert(id, node);
        if self.has_cycle() {
            self.nodes.remove(&id);
            return Err(MstError::RuleViolation(format!(
                "adding UnlockNode {id} introduces a prerequisite cycle"
            )));
        }
        Ok(())
    }

    /// Lookup an unlock node by ID.
    #[inline]
    #[must_use]
    pub fn node(&self, id: u32) -> Option<&UnlockNode> {
        self.nodes.get(&id)
    }

    /// Validate that every prerequisite ID exists and the graph contains zero cycles.
    pub fn validate(&self) -> Result<(), MstError> {
        for node in self.nodes.values() {
            for &prereq in &node.prerequisites {
                if !self.nodes.contains_key(&prereq) {
                    return Err(MstError::UnknownId {
                        kind: "unlock_prerequisite",
                        key: prereq.to_string(),
                    });
                }
            }
        }
        if self.has_cycle() {
            return Err(MstError::RuleViolation(
                "cycle detected in UnlockDag".to_string(),
            ));
        }
        Ok(())
    }

    /// Deterministic topological order (prerequisites before dependents).
    pub fn topological_order(&self) -> Result<Vec<u32>, MstError> {
        self.validate()?;

        let mut indegree: BTreeMap<u32, usize> = BTreeMap::new();
        let mut dependents: HashMap<u32, Vec<u32>> = HashMap::new();
        for (&id, node) in &self.nodes {
            let unique_prereqs: BTreeSet<u32> = node.prerequisites.iter().copied().collect();
            indegree.insert(id, unique_prereqs.len());
            for prereq in unique_prereqs {
                dependents.entry(prereq).or_default().push(id);
            }
        }

        let mut queue: VecDeque<u32> = indegree
            .iter()
            .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
            .collect();
        let mut order = Vec::with_capacity(self.nodes.len());

        while let Some(id) = queue.pop_front() {
            order.push(id);
            if let Some(children) = dependents.get(&id) {
                let mut sorted_children = children.clone();
                sorted_children.sort_unstable();
                for child in sorted_children {
                    if let Some(deg) = indegree.get_mut(&child) {
                        *deg -= 1;
                        if *deg == 0 {
                            queue.push_back(child);
                        }
                    }
                }
            }
        }

        if order.len() != self.nodes.len() {
            return Err(MstError::RuleViolation(
                "cycle detected in UnlockDag".to_string(),
            ));
        }
        Ok(order)
    }

    /// Convenience wrapper calling [`PlayerProgression::try_unlock`].
    pub fn try_unlock(
        &self,
        progression: &mut PlayerProgression,
        node_id: u32,
    ) -> Result<&UnlockNode, MstError> {
        progression.try_unlock(node_id, self)
    }

    /// Construct a starter MST survival tech-tree DAG wired to real `MstRegistry` IDs.
    pub fn builtin_survival_tree(registry: &MstRegistry) -> Result<Self, MstError> {
        let mut dag = Self::new();
        let recipe = |row: &str| -> Vec<RecipeId> {
            registry
                .recipe_by_row
                .get(row)
                .copied()
                .into_iter()
                .collect()
        };
        let buildable = |row: &str| -> Vec<BuildableId> {
            registry
                .buildable_id(row)
                .into_iter()
                .collect()
        };

        dag.add_node(UnlockNode {
            id: 1,
            name: "Campfire & Primitive Survival".to_string(),
            prerequisites: vec![],
            unlock_point_cost: 1,
            required_skill: None,
            unlocked_recipes: recipe("Campfire"),
            unlocked_buildables: buildable("Campfire"),
        })?;
        dag.add_node(UnlockNode {
            id: 2,
            name: "Workbench & Wood Framing".to_string(),
            prerequisites: vec![1],
            unlock_point_cost: 1,
            required_skill: registry.skill_id("Construction").map(|s| (s, 1)),
            unlocked_recipes: recipe("Workbench"),
            unlocked_buildables: [
                buildable("Workbench"),
                buildable("Wooden_Foundation"),
                buildable("Cabinet_Wooden"),
            ]
            .concat(),
        })?;
        dag.add_node(UnlockNode {
            id: 3,
            name: "Smelting & Forging".to_string(),
            prerequisites: vec![2],
            unlock_point_cost: 2,
            required_skill: registry.skill_id("Smithing").map(|s| (s, 2)),
            unlocked_recipes: [recipe("Forge"), recipe("Smelter"), recipe("Iron_Ingot")].concat(),
            unlocked_buildables: [
                buildable("Forge"),
                buildable("Smelter"),
                buildable("Stone_Foundation"),
            ]
            .concat(),
        })?;

        dag.validate()?;
        Ok(dag)
    }

    fn has_cycle(&self) -> bool {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum VisitState {
            Visiting,
            Visited,
        }

        fn dfs(
            id: u32,
            nodes: &BTreeMap<u32, UnlockNode>,
            state: &mut HashMap<u32, VisitState>,
        ) -> bool {
            if let Some(&st) = state.get(&id) {
                return st == VisitState::Visiting;
            }
            let Some(node) = nodes.get(&id) else {
                return false;
            };
            state.insert(id, VisitState::Visiting);
            for &prereq in &node.prerequisites {
                if dfs(prereq, nodes, state) {
                    return true;
                }
            }
            state.insert(id, VisitState::Visited);
            false
        }

        let mut state = HashMap::with_capacity(self.nodes.len());
        self.nodes
            .keys()
            .any(|&id| !state.contains_key(&id) && dfs(id, &self.nodes, &mut state))
    }
}

/// Catalog denominators used to compute [`DatabankJournal`] completion ratio (`0.0..=1.0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabankTotals {
    pub items: usize,
    pub crops: usize,
    pub fishes: usize,
    pub biomes: usize,
    pub recipes: usize,
    pub lore_tags: usize,
}

impl DatabankTotals {
    /// Build totals directly from [`MstRegistry`] (`331` items, `28` crops, `20` fishes,
    /// `4` water biomes, `177` recipes, `0` lore tags).
    #[must_use]
    pub fn from_registry(registry: &MstRegistry) -> Self {
        Self {
            items: registry.items.len(),
            crops: registry.farmables.len(),
            fishes: registry.fishes.len(),
            biomes: registry.fishing_waters.len(),
            recipes: registry.recipes.len(),
            lore_tags: 0,
        }
    }

    /// Customize total discoverable biome and lore tag counts.
    #[inline]
    #[must_use]
    pub const fn with_biomes_and_lore(mut self, biomes: usize, lore_tags: usize) -> Self {
        self.biomes = biomes;
        self.lore_tags = lore_tags;
        self
    }

    /// Combined total across all 6 Databank categories.
    #[inline]
    #[must_use]
    pub const fn total(self) -> usize {
        self.items + self.crops + self.fishes + self.biomes + self.recipes + self.lore_tags
    }
}

/// Player Databank discovery journal tracking first-discovery timestamps (in seconds) across
/// items, crops, fishes, biomes, recipes, and lore tags (`Component`, `Serialize, Deserialize`).
#[derive(Component, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DatabankJournal {
    pub items: BTreeMap<ItemId, f64>,
    pub crops: BTreeMap<CropId, f64>,
    pub fishes: BTreeMap<FishId, f64>,
    pub biomes: BTreeMap<String, f64>,
    pub recipes: BTreeMap<RecipeId, f64>,
    pub lore_tags: BTreeMap<String, f64>,
}

impl DatabankJournal {
    /// Create an empty Databank journal.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record discovery of an item, returning `true` if newly discovered.
    pub fn discover_item(&mut self, item: ItemId, timestamp_s: f64) -> bool {
        if !item.is_valid() || self.items.contains_key(&item) {
            return false;
        }
        self.items.insert(item, timestamp_s);
        true
    }

    /// Record discovery of a crop, returning `true` if newly discovered.
    pub fn discover_crop(&mut self, crop: CropId, timestamp_s: f64) -> bool {
        if !crop.is_valid() || self.crops.contains_key(&crop) {
            return false;
        }
        self.crops.insert(crop, timestamp_s);
        true
    }

    /// Record discovery of a fish species, returning `true` if newly discovered.
    pub fn discover_fish(&mut self, fish: FishId, timestamp_s: f64) -> bool {
        if !fish.is_valid() || self.fishes.contains_key(&fish) {
            return false;
        }
        self.fishes.insert(fish, timestamp_s);
        true
    }

    /// Record discovery of a biome by name, returning `true` if newly discovered.
    pub fn discover_biome(&mut self, biome: impl Into<String>, timestamp_s: f64) -> bool {
        let key = biome.into();
        if key.is_empty() || self.biomes.contains_key(&key) {
            return false;
        }
        self.biomes.insert(key, timestamp_s);
        true
    }

    /// Record discovery of a `DT_FishingWaters` biome via [`WaterId`].
    pub fn discover_water_biome(
        &mut self,
        water: WaterId,
        registry: &MstRegistry,
        timestamp_s: f64,
    ) -> bool {
        let Some(def) = registry.water(water) else {
            return false;
        };
        self.discover_biome(def.row_name.clone(), timestamp_s)
    }

    /// Record discovery of a crafting recipe, returning `true` if newly discovered.
    pub fn discover_recipe(&mut self, recipe: RecipeId, timestamp_s: f64) -> bool {
        if !recipe.is_valid() || self.recipes.contains_key(&recipe) {
            return false;
        }
        self.recipes.insert(recipe, timestamp_s);
        true
    }

    /// Record discovery of a lore tag, returning `true` if newly discovered.
    pub fn discover_lore(&mut self, lore_tag: impl Into<String>, timestamp_s: f64) -> bool {
        let key = lore_tag.into();
        if key.is_empty() || self.lore_tags.contains_key(&key) {
            return false;
        }
        self.lore_tags.insert(key, timestamp_s);
        true
    }

    /// Total count of discovered entries across all categories.
    #[must_use]
    pub fn discovered_count(&self) -> usize {
        self.items.len()
            + self.crops.len()
            + self.fishes.len()
            + self.biomes.len()
            + self.recipes.len()
            + self.lore_tags.len()
    }

    /// Overall Databank completion ratio in `0.0..=1.0` against [`MstRegistry`].
    #[must_use]
    pub fn completion_ratio(&self, registry: &MstRegistry) -> f32 {
        self.completion_ratio_with_totals(&DatabankTotals::from_registry(registry))
    }

    /// Overall Databank completion ratio in `0.0..=1.0` against explicit [`DatabankTotals`].
    #[must_use]
    pub fn completion_ratio_with_totals(&self, totals: &DatabankTotals) -> f32 {
        let denom = totals.total();
        if denom == 0 {
            return 1.0;
        }
        let found = self.items.len().min(totals.items)
            + self.crops.len().min(totals.crops)
            + self.fishes.len().min(totals.fishes)
            + self.biomes.len().min(totals.biomes)
            + self.recipes.len().min(totals.recipes)
            + self.lore_tags.len().min(totals.lore_tags);
        (found as f32 / denom as f32).clamp(0.0, 1.0)
    }

    /// Overall Databank completion percentage in `0.0..=100.0`.
    #[must_use]
    pub fn completion_percentage(&self, registry: &MstRegistry) -> f32 {
        self.completion_ratio(registry) * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_32_skills_and_rich_curves_evaluate_exactly() {
        let reg = MstRegistry::builtin().expect("builtin registry");
        assert_eq!(reg.skills.len(), 32);
        assert!(reg.skill_id("Skill.Woodcutting").is_some());
        assert!(reg.skill_id("Woodcutting").is_some());
        assert!(reg.skill_id("Farming").is_some());
        assert!(reg.skill_id("Fishing").is_some());
        assert!(reg.skill_id("Construction").is_some());

        let scaling_keys = reg
            .curves
            .get(CURVE_SKILL_ATTRIBUTE_SCALING_DEFAULT)
            .expect("DA_SkillAttributeScalingDefault");
        assert_eq!(scaling_keys.len(), 10);
        // Channel 0: (1.0, 0.0) .. (99.0, 0.6)
        assert!((eval_curve(scaling_keys, 0, 0.0) - 0.0).abs() < 1e-5);
        assert!((eval_curve(scaling_keys, 0, 1.0) - 0.0).abs() < 1e-5);
        assert!((eval_curve(scaling_keys, 0, 50.0) - 0.3).abs() < 1e-4);
        assert!((eval_curve(scaling_keys, 0, 99.0) - 0.6).abs() < 1e-5);
        assert!((eval_curve(scaling_keys, 0, 120.0) - 0.6).abs() < 1e-5);
        // Channel 1: (0.0, 0.0) .. (99.0, -5.0)
        assert!((eval_curve(scaling_keys, 1, 49.5) - -2.5).abs() < 1e-4);
        // Channel 3: (0.0, 0.0) .. (1.0, 1000.0)
        assert!((eval_curve(scaling_keys, 3, 0.25) - 250.0).abs() < 1e-3);

        let attr_keys = reg
            .curves
            .get(CURVE_ATTRIBUTE_POINT_VALUE_BASE)
            .expect("DA_Attribute_Point_Value_Base");
        assert_eq!(attr_keys.len(), 16);
        for ch in 0..8 {
            assert!((eval_curve(attr_keys, ch, 0.0) - 0.0).abs() < 1e-5);
            assert!((eval_curve(attr_keys, ch, 0.5) - 250.0).abs() < 1e-3);
            assert!((eval_curve(attr_keys, ch, 1.0) - 500.0).abs() < 1e-3);
        }
    }

    #[test]
    fn multi_level_xp_grants_and_attribute_point_spending() {
        let reg = MstRegistry::builtin().expect("builtin registry");
        let mut prog = PlayerProgression::new(&reg);
        assert_eq!(prog.unlock_points, 2);
        assert_eq!(prog.max_level, 100);
        assert_eq!(prog.skills.len(), 32);

        let woodcutting = reg.skill_id("Woodcutting").unwrap();
        // Level 1->2 = 110 XP, 2->3 = 120 XP, 3->4 = 130 XP (total 360 XP -> level 4 + 40 leftover)
        let outcome = prog.add_xp(woodcutting, 400.0, &reg).unwrap();
        assert_eq!(outcome.old_level, 1);
        assert_eq!(outcome.new_level, 4);
        assert_eq!(outcome.levels_gained, 3);
        assert_eq!(outcome.skill_points_awarded, 3);
        assert_eq!(outcome.attribute_points_awarded, 3);
        assert_eq!(outcome.unlock_points_awarded, 3);

        assert_eq!(prog.skill_level(woodcutting), 4);
        assert!((prog.skill_state(woodcutting).unwrap().xp - 40.0).abs() < 1e-3);
        assert!((prog.skill_state(woodcutting).unwrap().total_xp - 400.0).abs() < 1e-3);
        assert_eq!(prog.skill_points, 3);
        assert_eq!(prog.attribute_points, 3);
        assert_eq!(prog.unlock_points, 5);

        // Spend attribute points on channel 0 using DA_Attribute_Point_Value_Base (2 pts -> t=0.02 -> 10.0)
        let bonus1 = prog.spend_attribute_points(0, 2, &reg).unwrap();
        assert!((bonus1 - 10.0).abs() < 1e-3);
        assert_eq!(prog.attribute_points, 1);
        let bonus2 = prog.spend_attribute_points(0, 1, &reg).unwrap();
        assert!((bonus2 - 15.0).abs() < 1e-3);
        assert_eq!(prog.attribute_points, 0);
        assert!((prog.attribute_bonus(0, &reg).unwrap() - 15.0).abs() < 1e-3);

        // Cannot overspend attribute points or target invalid channel
        assert!(prog.spend_attribute_points(0, 1, &reg).is_err());
        prog.attribute_points = 5;
        assert!(prog.spend_attribute_points(99, 1, &reg).is_err());

        // Skill attribute scaling channel 0 reads level 4 on 1..99 -> 0.6 * 3/98
        let scale0 = prog.skill_attribute_scaling(woodcutting, 0, &reg).unwrap();
        assert!((scale0 - (0.6 * 3.0 / 98.0)).abs() < 1e-5);
    }

    #[test]
    fn unlock_dag_enforces_acyclicity_prerequisites_and_unlocks_recipes() {
        let reg = MstRegistry::builtin().expect("builtin registry");
        let mut dag = UnlockDag::builtin_survival_tree(&reg).unwrap();
        let topo = dag.topological_order().unwrap();
        assert_eq!(topo, vec![1, 2, 3]);

        // Cycle rejection: attempt to add node 4 depending on 2, then close cycle 1 -> 4? Wait:
        // test direct cycle when node 10 -> 11 -> 10
        dag.add_node(UnlockNode {
            id: 10,
            name: "CycleA".to_string(),
            prerequisites: vec![11],
            unlock_point_cost: 0,
            required_skill: None,
            unlocked_recipes: vec![],
            unlocked_buildables: vec![],
        })
        .unwrap();
        let cycle_err = dag.add_node(UnlockNode {
            id: 11,
            name: "CycleB".to_string(),
            prerequisites: vec![10],
            unlock_point_cost: 0,
            required_skill: None,
            unlocked_recipes: vec![],
            unlocked_buildables: vec![],
        });
        assert!(cycle_err.is_err());

        // Remove temporary dangling node 10 so DAG validates cleanly
        dag.nodes.remove(&10);
        dag.validate().unwrap();

        let mut prog = PlayerProgression::new(&reg);
        // Cannot skip prerequisite 1 to unlock 2
        assert!(prog.try_unlock(2, &dag).is_err());

        // Unlock node 1 (cost 1)
        prog.try_unlock(1, &dag).unwrap();
        assert!(prog.is_node_unlocked(1));
        assert_eq!(prog.unlock_points, 1);
        let campfire_recipe = *reg.recipe_by_row.get("Campfire").unwrap();
        let campfire_buildable = reg.buildable_id("Campfire").unwrap();
        assert!(prog.is_recipe_unlocked(campfire_recipe));
        assert!(prog.is_buildable_unlocked(campfire_buildable));

        // Unlock node 2 (cost 1, prerequisite 1 satisfied, Construction level 1 satisfied)
        prog.try_unlock(2, &dag).unwrap();
        assert!(prog.is_node_unlocked(2));
        assert_eq!(prog.unlock_points, 0);
        let workbench_buildable = reg.buildable_id("Workbench").unwrap();
        assert!(prog.is_buildable_unlocked(workbench_buildable));

        // Node 3 requires Smithing lvl 2 AND 2 unlock points
        assert!(prog.try_unlock(3, &dag).is_err());
        let smithing = reg.skill_id("Smithing").unwrap();
        prog.add_xp(smithing, 300.0, &reg).unwrap(); // levels up -> gains unlock points & Smithing >= 2
        assert!(prog.skill_level(smithing) >= 2);
        prog.try_unlock(3, &dag).unwrap();
        assert!(prog.is_node_unlocked(3));
        assert!(prog.is_buildable_unlocked(reg.buildable_id("Forge").unwrap()));
    }

    #[test]
    fn databank_journal_tracks_timestamps_and_completion_percentage() {
        let reg = MstRegistry::builtin().expect("builtin registry");
        let mut journal = DatabankJournal::new();
        assert_eq!(journal.completion_ratio(&reg), 0.0);

        let log_id = reg.item_id("Wooden_Log").unwrap();
        let apple_id = reg.crop_id("Apple").unwrap();
        let carp_id = *reg.fish_by_row.get("Carp").unwrap();
        let lake_id = reg.water_id("Lake").unwrap();
        let campfire_recipe = *reg.recipe_by_row.get("Campfire").unwrap();

        assert!(journal.discover_item(log_id, 12.5));
        // Duplicate discovery preserves original timestamp and returns false
        assert!(!journal.discover_item(log_id, 99.0));
        assert_eq!(journal.items.get(&log_id), Some(&12.5));

        assert!(journal.discover_crop(apple_id, 20.0));
        assert!(journal.discover_fish(carp_id, 30.0));
        assert!(journal.discover_water_biome(lake_id, &reg, 40.0));
        assert!(journal.discover_recipe(campfire_recipe, 50.0));
        assert!(journal.discover_lore("Lore.Survival.FirstFire", 60.0));

        assert_eq!(journal.discovered_count(), 6);

        let totals = DatabankTotals::from_registry(&reg).with_biomes_and_lore(4, 2);
        // 560 from registry + 2 lore = 562 total; 6 discovered -> 6 / 562
        let expected = 6.0 / 562.0;
        assert!((journal.completion_ratio_with_totals(&totals) - expected).abs() < 1e-6);

        // Full completion clamps cleanly to 1.0
        for item in &reg.items {
            journal.discover_item(item.id, 1.0);
        }
        for crop in &reg.farmables {
            journal.discover_crop(crop.id, 1.0);
        }
        for fish in &reg.fishes {
            journal.discover_fish(fish.id, 1.0);
        }
        for water in &reg.fishing_waters {
            journal.discover_water_biome(water.id, &reg, 1.0);
        }
        for recipe in &reg.recipes {
            journal.discover_recipe(recipe.id, 1.0);
        }
        assert!((journal.completion_ratio(&reg) - 1.0).abs() < 1e-6);
        assert!((journal.completion_percentage(&reg) - 100.0).abs() < 1e-4);

        // Serialization round-trip (Wave 3 GlobalSave)
        let mut prog = PlayerProgression::new(&reg);
        prog.add_xp(reg.skill_id("Fishing").unwrap(), 200.0, &reg)
            .unwrap();
        let prog_json = serde_json::to_string(&prog).unwrap();
        let prog_back: PlayerProgression = serde_json::from_str(&prog_json).unwrap();
        assert_eq!(prog, prog_back);

        let db_json = serde_json::to_string(&journal).unwrap();
        let db_back: DatabankJournal = serde_json::from_str(&db_json).unwrap();
        assert_eq!(journal, db_back);
    }

    #[test]
    fn edge_cases_max_level_diamond_dag_and_ecs_integration() {
        let reg = MstRegistry::builtin().expect("builtin registry");
        let mining = reg.skill_id("Mining").unwrap();

        // Unsorted curve keys, duplicate timestamps, NaN/inf handling
        let custom_keys = [
            CurveKey {
                channel: 0,
                time: 10.0,
                value: 100.0,
            },
            CurveKey {
                channel: 0,
                time: 0.0,
                value: 0.0,
            },
        ];
        assert!((eval_curve(&custom_keys, 0, 5.0) - 50.0).abs() < 1e-4);
        assert_eq!(eval_curve(&custom_keys, 0, f32::NAN), 0.0);
        assert_eq!(eval_curve(&custom_keys, 0, f32::INFINITY), 100.0);
        assert_eq!(eval_curve(&custom_keys, 0, f32::NEG_INFINITY), 0.0);

        // Max level cap + negative XP guard + 100 attribute point cap
        let mut prog = PlayerProgression::new(&reg);
        assert!(prog.add_xp(mining, -5.0, &reg).is_err());
        assert!(prog.add_xp(SkillId::INVALID, 10.0, &reg).is_err());

        let huge = prog.add_xp(mining, 1_000_000.0, &reg).unwrap();
        assert_eq!(huge.new_level, 100);
        assert_eq!(huge.levels_gained, 99);
        assert_eq!(prog.skill_state(mining).unwrap().xp, 0.0);

        // Attribute cap at 100 points per channel -> 500.0 bonus
        prog.attribute_points = 120;
        let max_bonus = prog.spend_attribute_points(7, 100, &reg).unwrap();
        assert!((max_bonus - 500.0).abs() < 1e-3);
        assert!(prog.spend_attribute_points(7, 1, &reg).is_err());

        // Spend skill points directly
        let alchemy = reg.skill_id("Alchemy").unwrap();
        let new_alch = prog.spend_skill_points(alchemy, 4, &reg).unwrap();
        assert_eq!(new_alch, 5);

        // Diamond DAG + self-dependency + duplicate unlock rejection
        let mut diamond = UnlockDag::new();
        assert!(
            diamond
                .add_node(UnlockNode {
                    id: 1,
                    name: "SelfLoop".to_string(),
                    prerequisites: vec![1],
                    unlock_point_cost: 0,
                    required_skill: None,
                    unlocked_recipes: vec![],
                    unlocked_buildables: vec![],
                })
                .is_err()
        );
        for (id, prereqs) in [(1, vec![]), (2, vec![1]), (3, vec![1]), (4, vec![2, 3])] {
            diamond
                .add_node(UnlockNode {
                    id,
                    name: format!("Node{id}"),
                    prerequisites: prereqs,
                    unlock_point_cost: 1,
                    required_skill: None,
                    unlocked_recipes: vec![],
                    unlocked_buildables: vec![],
                })
                .unwrap();
        }
        assert_eq!(diamond.topological_order().unwrap(), vec![1, 2, 3, 4]);

        let mut p2 = PlayerProgression::new(&reg);
        p2.unlock_points = 10;
        p2.try_unlock(1, &diamond).unwrap();
        assert!(p2.try_unlock(1, &diamond).is_err()); // no double-unlock
        p2.try_unlock(2, &diamond).unwrap();
        assert!(!p2.can_unlock(4, &diamond)); // still needs 3
        p2.try_unlock(3, &diamond).unwrap();
        assert!(p2.can_unlock(4, &diamond));
        diamond.try_unlock(&mut p2, 4).unwrap();
        assert!(p2.is_node_unlocked(4));

        // Databank biome string discovery + bevy_ecs component/resource check
        let mut db = DatabankJournal::new();
        assert!(db.discover_biome("Highland_Pine_Forest", 5.0));
        assert!(!db.discover_biome("Highland_Pine_Forest", 12.0));
        assert_eq!(db.biomes.get("Highland_Pine_Forest"), Some(&5.0));

        let mut ecs = bevy_ecs::world::World::new();
        ecs.insert_resource(diamond);
        let player = ecs.spawn((p2, db)).id();
        assert!(ecs.get::<PlayerProgression>(player).unwrap().is_node_unlocked(4));
        assert_eq!(ecs.get::<DatabankJournal>(player).unwrap().discovered_count(), 1);
    }
}
