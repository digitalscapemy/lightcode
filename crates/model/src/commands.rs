//! Everything the user can do, in one list. Ported from `commands.ts`.
//!
//! The command palette searches it, the cheat-sheet prints the ones with a
//! shortcut, and both read the shortcut text from [`crate::keys`], so a
//! feature is reachable by name even when its button is hidden or its gesture
//! forgotten, and no list of shortcuts can drift from the keys that actually
//! work.
//!
//! The renderer kept one module-level registry and closures over globals.
//! Here the registry is a value the UI owns, and `when` / `run` take a context
//! `C` the UI chooses (its app state, or a struct of window handles), so the
//! table stays free of any UI type.

use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::keys::ShortcutAction;

/// The name of an icon in the UI's icon set.
pub type IconName = &'static str;

/// The section a command is listed under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandGroup {
    General,
    TabsAndPanes,
    Navigate,
    Agents,
    Panels,
    Layout,
    View,
}

impl CommandGroup {
    /// The heading people read.
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::TabsAndPanes => "Tabs & panes",
            Self::Navigate => "Navigate",
            Self::Agents => "Agents",
            Self::Panels => "Panels",
            Self::Layout => "Layout",
            Self::View => "View",
        }
    }
}

/// Groups in the order the cheat-sheet and an empty palette show them.
pub const GROUP_ORDER: [CommandGroup; 7] = [
    CommandGroup::General,
    CommandGroup::TabsAndPanes,
    CommandGroup::Navigate,
    CommandGroup::Agents,
    CommandGroup::Panels,
    CommandGroup::Layout,
    CommandGroup::View,
];

/// A check run against the UI's context.
pub type When<C> = Box<dyn Fn(&C) -> bool>;
/// The action itself.
pub type Run<C> = Box<dyn Fn(&mut C)>;

/// One thing the user can do.
pub struct Command<C: ?Sized> {
    /// Stable id, also used to remember recent commands.
    pub id: String,
    pub title: String,
    pub group: CommandGroup,
    /// Extra words people might type for it.
    pub keywords: Option<String>,
    /// Its keyboard shortcut, if it has one.
    pub shortcut: Option<ShortcutAction>,
    pub icon: Option<IconName>,
    /// Hidden from the palette while this returns false.
    pub when: Option<When<C>>,
    pub run: Run<C>,
}

impl<C: ?Sized> Command<C> {
    /// A command with no keywords, shortcut, icon or condition.
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        group: CommandGroup,
        run: impl Fn(&mut C) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            group,
            keywords: None,
            shortcut: None,
            icon: None,
            when: None,
            run: Box::new(run),
        }
    }

    pub fn keywords(mut self, keywords: impl Into<String>) -> Self {
        self.keywords = Some(keywords.into());
        self
    }

    pub fn shortcut(mut self, action: ShortcutAction) -> Self {
        self.shortcut = Some(action);
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn when(mut self, when: impl Fn(&C) -> bool + 'static) -> Self {
        self.when = Some(Box::new(when));
        self
    }

    /// Whether the palette shows it now. A condition that panics hides the
    /// command rather than taking the palette down with it (the TypeScript
    /// caught a throwing `when` the same way).
    pub fn is_available(&self, ctx: &C) -> bool {
        match &self.when {
            None => true,
            Some(when) => catch_unwind(AssertUnwindSafe(|| when(ctx))).unwrap_or(false),
        }
    }
}

/// The table of commands.
pub struct CommandRegistry<C: ?Sized> {
    commands: Vec<Command<C>>,
}

impl<C: ?Sized> Default for CommandRegistry<C> {
    fn default() -> Self {
        Self { commands: Vec::new() }
    }
}

impl<C: ?Sized> CommandRegistry<C> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the whole table. A duplicate id is a programming error and is
    /// refused, leaving the previous table in place.
    pub fn register(&mut self, commands: Vec<Command<C>>) -> Result<(), String> {
        let mut ids = HashSet::new();
        for c in &commands {
            if !ids.insert(c.id.as_str()) {
                return Err(format!("duplicate command id: {}", c.id));
            }
        }
        self.commands = commands;
        Ok(())
    }

    pub fn all(&self) -> &[Command<C>] {
        &self.commands
    }

    /// The commands the palette shows right now.
    pub fn available(&self, ctx: &C) -> Vec<&Command<C>> {
        self.commands.iter().filter(|c| c.is_available(ctx)).collect()
    }

    pub fn get(&self, id: &str) -> Option<&Command<C>> {
        self.commands.iter().find(|c| c.id == id)
    }

    /// Run the command with this id; false when there is none.
    pub fn run(&self, id: &str, ctx: &mut C) -> bool {
        match self.get(id) {
            Some(c) => {
                (c.run)(ctx);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Ctx {
        split: bool,
        ran: Vec<&'static str>,
    }

    fn table() -> Vec<Command<Ctx>> {
        vec![
            Command::new("split-right", "Split right", CommandGroup::TabsAndPanes, |c: &mut Ctx| {
                c.ran.push("split-right")
            })
            .shortcut(ShortcutAction::SplitRight)
            .icon("split"),
            Command::new("unsplit", "Unsplit", CommandGroup::TabsAndPanes, |c: &mut Ctx| c.ran.push("unsplit"))
                .when(|c: &Ctx| c.split),
            Command::new("broken", "Broken", CommandGroup::General, |_: &mut Ctx| {})
                .keywords("never shown")
                .when(|_: &Ctx| panic!("boom")),
        ]
    }

    #[test]
    fn refuses_a_duplicate_id_and_keeps_the_old_table() {
        let mut reg = CommandRegistry::new();
        reg.register(table()).unwrap();
        let mut dup = table();
        dup.push(Command::new("unsplit", "Again", CommandGroup::View, |_: &mut Ctx| {}));
        assert_eq!(reg.register(dup).unwrap_err(), "duplicate command id: unsplit");
        assert_eq!(reg.all().len(), 3);
    }

    #[test]
    fn hides_commands_whose_condition_is_false_or_panics() {
        let mut reg = CommandRegistry::new();
        reg.register(table()).unwrap();
        let mut ctx = Ctx::default();
        let ids = |reg: &CommandRegistry<Ctx>, ctx: &Ctx| -> Vec<String> {
            reg.available(ctx).iter().map(|c| c.id.clone()).collect()
        };
        assert_eq!(ids(&reg, &ctx), ["split-right"]);
        ctx.split = true;
        assert_eq!(ids(&reg, &ctx), ["split-right", "unsplit"]);
    }

    #[test]
    fn runs_by_id() {
        let mut reg = CommandRegistry::new();
        reg.register(table()).unwrap();
        let mut ctx = Ctx::default();
        assert!(reg.run("split-right", &mut ctx));
        assert!(!reg.run("nope", &mut ctx));
        assert_eq!(ctx.ran, ["split-right"]);
        assert_eq!(reg.get("split-right").unwrap().shortcut, Some(ShortcutAction::SplitRight));
    }

    #[test]
    fn group_order_and_labels() {
        let labels: Vec<_> = GROUP_ORDER.iter().map(|g| g.label()).collect();
        assert_eq!(labels, ["General", "Tabs & panes", "Navigate", "Agents", "Panels", "Layout", "View"]);
    }
}
