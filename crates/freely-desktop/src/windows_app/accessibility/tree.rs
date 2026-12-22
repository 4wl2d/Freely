//! Last completed frame exposed to UI Automation. A button must still resolve
//! to the same command when an invocation arrives on the GPUI thread.
use super::target::node_id;
use super::{Choice, Invocation, Scope, Target};
use accesskit::{Action, Live, Node, NodeId, Rect, Role, Toggled, TreeId, TreeInfo, TreeUpdate};
use freely_desktop::kit::Mark;

const ROOT: NodeId = NodeId(0);
pub(super) const NODE_COUNT: usize = Target::ALL.len();

/// The mark a row draws on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Checked {
    /// One of several exclusive options.
    Radio(bool),
    /// An independent option that is on or off.
    Check(bool),
}

/// A button that opens and closes a list under it. Its node keeps one id
/// while the list opens and closes, so Narrator stays on it after a press
/// even though the page around it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Disclosure {
    /// The local speech model list, on Prepare's page and in the guide.
    Models,
}

/// Ids of disclosure nodes. Generations never reach this bit, so these ids
/// never meet the ids of other nodes.
const DISCLOSURE_IDS: u64 = 1 << 63;

fn disclosure_id(disclosure: Disclosure) -> NodeId {
    NodeId(DISCLOSURE_IDS | (disclosure as u64 + 1))
}

/// What a painted control announces besides its name. A radio row reads
/// as a radio button with SelectionItem.IsSelected, a check row as a check
/// box with its Toggle state, a disclosure as expanded or collapsed, and a
/// control GPUI painted without a click handler reports IsEnabled false.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct State {
    pub(super) checked: Option<Checked>,
    pub(super) disabled: bool,
    /// A disclosure button, and whether its list is open.
    pub(super) disclosure: Option<(Disclosure, bool)>,
}

impl State {
    pub(super) const DISABLED: Self = Self {
        checked: None,
        disabled: true,
        disclosure: None,
    };

    /// A disclosure button. UI Automation reads it through ExpandCollapse,
    /// which replaces Invoke for such a control.
    pub(super) const fn disclosure(disclosure: Disclosure, expanded: bool) -> Self {
        Self {
            checked: None,
            disabled: false,
            disclosure: Some((disclosure, expanded)),
        }
    }

    /// The state of a kit choice row. A disclosure row reads as a button.
    pub(super) fn marked(mark: Mark, selected: bool) -> Self {
        Self {
            checked: match mark {
                Mark::Radio => Some(Checked::Radio(selected)),
                Mark::Check => Some(Checked::Check(selected)),
                Mark::Disclosure => None,
            },
            disabled: false,
            disclosure: None,
        }
    }

    /// The role of a control that would otherwise be a plain button.
    fn role(self) -> Role {
        match self.checked {
            None => Role::Button,
            Some(Checked::Radio(_)) => Role::RadioButton,
            Some(Checked::Check(_)) => Role::CheckBox,
        }
    }

    /// Builds a command node: its role, its mark and whether UI Automation
    /// may invoke it.
    fn control(self, allowed: bool) -> Node {
        let mut node = Node::new(self.role());
        if let Some(Checked::Radio(on) | Checked::Check(on)) = self.checked {
            node.set_toggled(if on { Toggled::True } else { Toggled::False });
        }
        if let Some((_, expanded)) = self.disclosure {
            node.set_expanded(expanded);
        }
        if allowed && !self.disabled {
            node.add_action(Action::Click);
            if let Some((_, expanded)) = self.disclosure {
                node.add_action(if expanded {
                    Action::Collapse
                } else {
                    Action::Expand
                });
            }
        } else {
            node.set_disabled();
        }
        node
    }

    /// Whether `action` may run on a control in this state: Click on any
    /// command, Expand only on a closed disclosure and Collapse only on an
    /// open one.
    pub(super) fn accepts(self, action: Action) -> bool {
        match (action, self.disclosure) {
            (Action::Click, _) => true,
            (Action::Expand, Some((_, expanded))) => !expanded,
            (Action::Collapse, Some((_, expanded))) => expanded,
            _ => false,
        }
    }
}

#[derive(PartialEq)]
pub(super) struct Sample {
    pub(super) bounds: Rect,
    pub(super) label: String,
    pub(super) value: Option<String>,
    pub(super) state: State,
}

pub(super) fn record_sample(slot: &mut Option<Sample>, target: Target, sample: Sample) {
    if let Some(previous) = slot.as_mut() {
        if joined_row(previous, target, &sample) {
            return;
        }
    }
    *slot = Some(sample);
}

/// Merges only the rows that intersect this frame's viewport. Never keeps
/// transcript text from an older frame or a hidden part of the panel.
fn joined_row(previous: &mut Sample, target: Target, row: &Sample) -> bool {
    let (Target::Transcript, Some(words)) = (target, row.value.as_deref()) else {
        return false;
    };
    previous.bounds = previous.bounds.union(row.bounds);
    let text = previous.value.get_or_insert_with(String::new);
    text.push('\n');
    text.push_str(words);
    true
}

/// Records one painted fixed control. On a page that reads in paint order
/// it joins the painted choices where it was drawn instead of its fixed
/// slot. As in a slot, the last paint of a control in a frame wins.
pub(super) fn record_fixed(
    samples: &mut [Option<Sample>; NODE_COUNT],
    choices: &mut Vec<(Option<Choice>, Sample)>,
    in_paint_order: bool,
    target: Target,
    sample: Sample,
) {
    if !in_paint_order {
        return record_sample(&mut samples[target as usize], target, sample);
    }
    let choice = Some(Choice::InPlace(target));
    match choices.iter_mut().find(|(painted, _)| *painted == choice) {
        Some((_, previous)) => {
            if !joined_row(previous, target, &sample) {
                *previous = sample;
            }
        }
        None => choices.push((choice, sample)),
    }
}

/// A fixed control's node: its role, label, value and whether UI
/// Automation may invoke it.
fn fixed_node(target: Target, sample: &Sample, scope: &Scope) -> Node {
    let mut node = if target.role() == Role::Button {
        sample.state.control(scope.invocation(target).is_some())
    } else {
        Node::new(target.role())
    };
    node.set_label(sample.label.clone());
    node.set_bounds(sample.bounds);
    if target.role() == Role::Button {
        // A control's own words are its name, and the rest explains it.
        if let Some(help) = &sample.value {
            node.set_description(help.clone());
        }
    } else if let Some(value) = &sample.value {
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
    node
}

/// The action a fixed control may run now: only the one it was drawn for,
/// by the same owner.
fn fixed_invocation(previous: &Scope, current: &Scope, control: Target) -> Option<Invocation> {
    if !previous.same_owner(current, control) {
        return None;
    }
    let painted = previous.invocation(control)?;
    current
        .invocation(control)
        .filter(|action| *action == painted)
}

/// A command drawn in place whose words changed is a different command, as
/// for a fixed slot.
fn renamed_command((old, old_sample): &(Option<Choice>, Sample), new_sample: &Sample) -> bool {
    matches!(old, Some(Choice::InPlace(target)) if target.role() == Role::Button)
        && old_sample.label != new_sample.label
}

pub(super) struct Published {
    scope: Option<Scope>,
    generation: u64,
    samples: [Option<Sample>; NODE_COUNT],
    choices: Vec<(Option<Choice>, Sample)>,
}

/// One published control: a fixed slot or a painted choice.
enum Entry<'a> {
    Fixed(Target, &'a Sample),
    Choice(&'a Option<Choice>, &'a Sample),
}

impl Entry<'_> {
    fn sample(&self) -> &Sample {
        match self {
            Self::Fixed(_, sample) | Self::Choice(_, sample) => sample,
        }
    }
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
                .any(|(old, (new, sample))| old.0 != *new || renamed_command(old, sample))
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

    /// Every control with the id it is published under, fixed slots first
    /// and then the painted choices. A disclosure keeps one id however the
    /// page around it changes; its first paint in the frame takes it.
    fn entries(&self) -> Vec<(NodeId, Entry<'_>)> {
        let mut entries = Vec::new();
        if self.scope.is_none() {
            return entries;
        }
        let mut disclosures = Vec::new();
        let mut id = |usual: NodeId, sample: &Sample| match sample.state.disclosure {
            Some((disclosure, _)) if !disclosures.contains(&disclosure) => {
                disclosures.push(disclosure);
                disclosure_id(disclosure)
            }
            _ => usual,
        };
        for (target, sample) in Target::ALL.iter().copied().zip(&self.samples) {
            let Some(sample) = sample else { continue };
            entries.push((
                id(target.id(self.generation), sample),
                Entry::Fixed(target, sample),
            ));
        }
        for (index, (choice, sample)) in self.choices.iter().enumerate() {
            entries.push((
                id(node_id(self.generation, NODE_COUNT + index), sample),
                Entry::Choice(choice, sample),
            ));
        }
        entries
    }

    pub(super) fn tree(&self) -> TreeUpdate {
        let mut root = Node::new(Role::Window);
        root.set_label(match &self.scope {
            Some(Scope::Setup(scope)) => scope.settings_title().unwrap_or("Freely"),
            _ => "Freely",
        });
        let mut children = Vec::new();
        if let Some(scope) = &self.scope {
            for (id, entry) in self.entries() {
                let node = match entry {
                    Entry::Fixed(target, sample) => fixed_node(target, sample, scope),
                    Entry::Choice(Some(Choice::InPlace(target)), sample) => {
                        fixed_node(*target, sample, scope)
                    }
                    Entry::Choice(choice, sample) => {
                        let mut node = match choice {
                            Some(choice) => sample.state.control(choice.allowed(scope, scope)),
                            None => Node::new(Role::Label),
                        };
                        node.set_label(sample.label.clone());
                        node.set_bounds(sample.bounds);
                        if choice.is_none() {
                            node.set_value(sample.label.clone());
                        }
                        node
                    }
                };
                children.push((id, node));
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

    /// What UI Automation's Invoke runs, as `invoke_action` with Click.
    #[cfg(test)]
    pub(super) fn invoke(&self, target: NodeId, current: &Scope) -> Option<Invocation> {
        self.invoke_action(target, Action::Click, current)
    }

    /// The command a UI Automation request runs: Invoke sends Click, and a
    /// disclosure's ExpandCollapse sends Expand or Collapse, which run only
    /// while the published list is closed or open.
    pub(super) fn invoke_action(
        &self,
        target: NodeId,
        action: Action,
        current: &Scope,
    ) -> Option<Invocation> {
        let previous = self.scope.as_ref()?;
        let (_, entry) = self.entries().into_iter().find(|(id, _)| *id == target)?;
        // A control painted without a click handler never runs from UI
        // Automation either.
        let state = entry.sample().state;
        if state.disabled || !state.accepts(action) {
            return None;
        }
        match entry {
            Entry::Fixed(control, _) => fixed_invocation(previous, current, control),
            Entry::Choice(Some(Choice::InPlace(control)), _) => {
                fixed_invocation(previous, current, *control)
            }
            Entry::Choice(choice, _) => {
                let choice = choice.as_ref()?;
                choice
                    .allowed(previous, current)
                    .then(|| Invocation::Choice(choice.clone()))
            }
        }
    }
}

#[cfg(test)]
mod tests;
