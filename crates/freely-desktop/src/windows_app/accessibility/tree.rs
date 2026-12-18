//! Last completed frame exposed to UI Automation. A button must still resolve
//! to the same command when an invocation arrives on the GPUI thread.
use super::target::node_id;
use super::{Choice, Invocation, Scope, Target};
use accesskit::{Action, Live, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate};

const ROOT: NodeId = NodeId(0);
pub(super) const NODE_COUNT: usize = Target::ALL.len();

#[derive(PartialEq)]
pub(super) struct Sample {
    pub(super) bounds: Rect,
    pub(super) label: String,
    pub(super) value: Option<String>,
}

pub(super) fn record_sample(slot: &mut Option<Sample>, target: Target, sample: Sample) {
    // Merge only the rows that intersect this frame's viewport. Never keep
    // transcript text from an older frame or a hidden part of the panel.
    if target == Target::Transcript {
        if let (Some(previous), Some(row)) = (slot.as_mut(), sample.value.as_deref()) {
            previous.bounds = previous.bounds.union(sample.bounds);
            let text = previous.value.get_or_insert_with(String::new);
            text.push('\n');
            text.push_str(row);
            return;
        }
    }
    *slot = Some(sample);
}

pub(super) struct Published {
    scope: Option<Scope>,
    generation: u64,
    samples: [Option<Sample>; NODE_COUNT],
    choices: Vec<(Option<Choice>, Sample)>,
}

pub(super) fn empty_samples() -> [Option<Sample>; NODE_COUNT] {
    std::array::from_fn(|_| None)
}

impl Default for Published {
    fn default() -> Self {
        Self {
            scope: None,
            generation: 0,
            samples: empty_samples(),
            choices: Vec::new(),
        }
    }
}

impl Published {
    pub(super) fn update_choices(&mut self, mut next: Vec<(Option<Choice>, Sample)>) -> bool {
        if matches!(self.scope, Some(Scope::PrivacyOnly)) {
            next.retain(|(choice, _)| {
                matches!(choice, Some(Choice::Privacy(_) | Choice::RetryPrivacy(_)))
            });
        }
        if self.choices == next {
            return false;
        }
        if self.choices.len() != next.len()
            || self
                .choices
                .iter()
                .zip(&next)
                .any(|((old, _), (new, _))| old != new)
        {
            self.generation += 1;
        }
        self.choices = next;
        true
    }

    pub(super) fn update(
        &mut self,
        scope: Option<Scope>,
        mut samples: [Option<Sample>; NODE_COUNT],
    ) -> bool {
        if matches!(scope, Some(Scope::Actions)) {
            let status = samples[Target::ActionsStatus as usize].take();
            samples = empty_samples();
            samples[Target::ActionsStatus as usize] = status;
        } else if matches!(scope, Some(Scope::PrivacyOnly)) {
            let status = samples[Target::PrivacyStatus as usize].take();
            samples = empty_samples();
            samples[Target::PrivacyStatus as usize] = status;
        }
        if self.scope == scope && self.samples == samples {
            return false;
        }
        // Changing displayed text (levels, elapsed time, answer tokens) keeps
        // the same node IDs. Replacing or hiding a command must retire them.
        let same_generation = self.scope == scope
            && Target::ALL
                .iter()
                .copied()
                .filter(|target| target.role() == Role::Button)
                .all(|target| {
                    let index = target as usize;
                    self.samples[index].as_ref().map(|sample| &sample.label)
                        == samples[index].as_ref().map(|sample| &sample.label)
                });
        if !same_generation {
            self.generation += 1;
            self.choices.clear();
        }
        self.scope = scope;
        self.samples = samples;
        true
    }

    pub(super) fn tree(&self) -> TreeUpdate {
        let mut root = Node::new(Role::Window);
        root.set_label(match &self.scope {
            Some(Scope::Setup(scope)) => scope.settings_title().unwrap_or("Freely"),
            _ => "Freely",
        });
        let mut children = Vec::new();
        if let Some(scope) = &self.scope {
            for (target, sample) in Target::ALL.iter().copied().zip(&self.samples) {
                let Some(sample) = sample else { continue };
                let mut node = Node::new(target.role());
                node.set_label(sample.label.clone());
                node.set_bounds(sample.bounds);
                if let Some(value) = &sample.value {
                    // Narrator reads the Name of read-only text controls.
                    node.set_label(value.clone());
                    node.set_description(sample.label.clone());
                    node.set_value(value.clone());
                } else if node.role() == Role::Label {
                    // AccessKit puts a Label's value in UI Automation's Name.
                    node.set_value(sample.label.clone());
                }
                // A download's progress updates frequently. Announce other status changes.
                if node.role() == Role::Status && target != Target::ModelStatus {
                    node.set_live(Live::Polite);
                }
                if node.role() == Role::Button {
                    if scope.invocation(target).is_some() {
                        node.add_action(Action::Click);
                    } else {
                        node.set_disabled();
                    }
                }
                children.push((target.id(self.generation), node));
            }
            for (index, (choice, sample)) in self.choices.iter().enumerate() {
                let mut node = Node::new(if choice.is_some() {
                    Role::Button
                } else {
                    Role::Label
                });
                node.set_label(sample.label.clone());
                node.set_bounds(sample.bounds);
                if let Some(choice) = choice {
                    if choice.allowed(scope, scope) {
                        node.add_action(Action::Click);
                    } else {
                        node.set_disabled();
                    }
                } else {
                    node.set_value(sample.label.clone());
                }
                children.push((node_id(self.generation, NODE_COUNT + index), node));
            }
        }
        root.set_children(children.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        children.push((ROOT, root));
        TreeUpdate {
            nodes: children,
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            // Nothing in this projection replaces GPUI's keyboard focus path.
            focus: ROOT,
        }
    }

    pub(super) fn invoke(&self, target: NodeId, current: &Scope) -> Option<Invocation> {
        let previous = self.scope.as_ref()?;
        let index = (target.0 as u32).checked_sub(1)? as usize;
        if target != node_id(self.generation, index) {
            return None;
        }
        if let Some(choice_index) = index.checked_sub(NODE_COUNT) {
            let choice = self.choices.get(choice_index)?.0.as_ref()?;
            return choice
                .allowed(previous, current)
                .then(|| Invocation::Choice(choice.clone()));
        }
        self.samples[index].as_ref()?;
        let control = Target::ALL[index];
        if !previous.same_owner(current, control) {
            return None;
        }
        let painted = previous.invocation(control)?;
        current
            .invocation(control)
            .filter(|action| *action == painted)
    }
}

#[cfg(test)]
mod tests;
