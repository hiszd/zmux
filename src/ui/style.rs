use std::collections::{
  HashMap,
  HashSet,
};

use ratatui::{
  buffer::Buffer,
  layout::Rect,
  style::{
    Color,
    Modifier,
    Style,
  },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StyleAttribute<T> {
  Value(T),
  Reference(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ColorDefinition {
  Value(Color),
  Reference(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ColorSource {
  Value(Color),
  Color(String),
  Group(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StyleDefinition {
  pub fg: Option<ColorSource>,
  pub bg: Option<ColorSource>,
  pub bold: Option<StyleAttribute<bool>>,
  pub italic: Option<StyleAttribute<bool>>,
  pub underline: Option<StyleAttribute<bool>>,
  pub reverse: Option<StyleAttribute<bool>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StyleDefinitionPatch {
  pub fg: Option<Result<ColorSource, String>>,
  pub bg: Option<Result<ColorSource, String>>,
  pub bold: Option<Result<StyleAttribute<bool>, String>>,
  pub italic: Option<Result<StyleAttribute<bool>, String>>,
  pub underline: Option<Result<StyleAttribute<bool>, String>>,
  pub reverse: Option<Result<StyleAttribute<bool>, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StyleSource {
  Inline(Style),
  Group(String),
}

impl Default for StyleSource {
  fn default() -> Self { Self::Inline(Style::default()) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefinitionField {
  Fg,
  Bg,
  Bold,
  Italic,
  Underline,
  Reverse,
}

impl DefinitionField {
  const ALL: [Self; 6] =
    [Self::Fg, Self::Bg, Self::Bold, Self::Italic, Self::Underline, Self::Reverse];

  fn label(self) -> &'static str {
    match self {
      Self::Fg => "fg",
      Self::Bg => "bg",
      Self::Bold => "bold",
      Self::Italic => "italic",
      Self::Underline => "underline",
      Self::Reverse => "reverse",
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorScope {
  Theme,
  Default,
}

impl ColorScope {
  fn label(self) -> &'static str {
    match self {
      Self::Theme => "theme",
      Self::Default => "default",
    }
  }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ThemeDefinition {
  colors: HashMap<String, ColorDefinition>,
  groups: HashMap<String, StyleDefinition>,
}

#[derive(Clone, Copy)]
struct ColorContext<'a> {
  theme_colors: Option<&'a HashMap<String, ColorDefinition>>,
  default_colors: Option<&'a HashMap<String, ColorDefinition>>,
  builtin_colors: &'a HashMap<String, Color>,
}

struct IssueReporter<'a> {
  theme_name: &'a str,
  warnings: &'a mut Vec<String>,
  warned: &'a mut HashSet<String>,
}

impl IssueReporter<'_> {
  fn report(&mut self, item: &str, reason: &str, outcome: &str) {
    let message = format!("theme '{}' {item} is invalid ({reason}); {outcome}", self.theme_name);
    if self.warned.insert(message.clone()) {
      tracing::warn!(target: "zmux::operation", "{message}");
      self.warnings.push(message);
    }
  }
}

struct ThemeContext<'a> {
  previous: &'a ThemeDefinition,
  active: &'a HashMap<String, StyleDefinition>,
  builtin_colors: &'a HashMap<String, Color>,
  builtin_groups: &'a HashMap<String, StyleDefinition>,
  default_colors: Option<&'a HashMap<String, ColorDefinition>>,
  is_default: bool,
}

struct FieldContext<'a> {
  group_name: &'a str,
  reason: &'a str,
  groups: &'a HashMap<String, StyleDefinition>,
  previous: Option<&'a StyleDefinition>,
  builtin: Option<&'a StyleDefinition>,
}

/// Per-Client style groups and named themes.
///
/// A theme carries both color definitions and style groups. Color names resolve
/// against the active theme, then the current `default` theme, then immutable
/// builtin values. Theme definitions are validated when they are defined; live
/// fallback references are re-resolved on each redraw.
pub(crate) struct StyleRegistry {
  groups: HashMap<String, StyleDefinition>,
  themes: HashMap<String, ThemeDefinition>,
  resolved: HashMap<String, Style>,
  active_theme: String,
  builtin_colors: HashMap<String, Color>,
  builtin_groups: HashMap<String, StyleDefinition>,
  builtin_captured: bool,
}

impl Default for StyleRegistry {
  fn default() -> Self {
    Self {
      groups: HashMap::new(),
      themes: HashMap::new(),
      resolved: HashMap::new(),
      active_theme: String::new(),
      builtin_colors: builtin_ansi_colors(),
      builtin_groups: HashMap::new(),
      builtin_captured: false,
    }
  }
}

impl StyleRegistry {
  pub(crate) fn create_group(
    &mut self,
    name: String,
    definition: StyleDefinition,
  ) -> Result<bool, String> {
    validate_name(&name, "style group")?;
    let mut candidate = self.groups.clone();
    candidate.insert(name.clone(), definition.clone());
    {
      let context = self.active_color_context();
      validate_group(&candidate, &name, &context)?;
      let resolved = resolve_all(&candidate, &context)?;
      let changed = self.groups != candidate;
      self.groups = candidate;
      self.resolved = resolved;
      Ok(changed)
    }
  }

  pub(crate) fn define_theme(
    &mut self,
    name: String,
    color_patch: HashMap<String, Result<ColorDefinition, String>>,
    group_patch: HashMap<String, StyleDefinitionPatch>,
  ) -> Result<(bool, Vec<String>), String> {
    validate_name(&name, "theme")?;
    let mut warnings = Vec::new();
    let mut warned = HashSet::new();
    let is_default = name == "default";
    let existing = self.themes.get(&name).cloned().unwrap_or_default();
    let default_colors = self.themes.get("default").map(|theme| theme.colors.clone());
    let mut candidate = existing.clone();
    let mut reporter = IssueReporter {
      theme_name: &name,
      warnings: &mut warnings,
      warned: &mut warned,
    };
    let theme_context = ThemeContext {
      previous: &existing,
      active: &self.groups,
      builtin_colors: &self.builtin_colors,
      builtin_groups: &self.builtin_groups,
      default_colors: default_colors.as_ref(),
      is_default,
    };

    apply_color_patch(&mut candidate.colors, &color_patch, &theme_context, &mut reporter);
    stabilize_colors(&mut candidate, &theme_context, &mut reporter);
    apply_group_patch(
      &mut candidate.groups,
      &candidate.colors,
      &group_patch,
      &theme_context,
      &mut reporter,
    );
    stabilize_groups(&mut candidate, &theme_context, &mut reporter);

    let context = candidate_context(
      &candidate.colors,
      theme_context.default_colors,
      theme_context.builtin_colors,
      theme_context.is_default,
    );
    let validation_map = validation_groups(theme_context.active, &candidate);
    let color_names: Vec<String> = candidate.colors.keys().cloned().collect();
    let group_names: Vec<String> = candidate.groups.keys().cloned().collect();
    let mut color_removals = Vec::new();
    let mut group_clears = Vec::new();
    for color in color_names {
      if let Err(reason) = resolve_named_color(&color, &context, &mut Vec::new()) {
        reporter.report(&format!("color '{color}'"), &reason, "skipped");
        color_removals.push(color);
      }
    }
    for group in group_names {
      let fields = validation_map
        .get(&group)
        .map(|_| invalid_definition_fields(&validation_map, &context, &group))
        .unwrap_or_default();
      for (field, reason) in fields {
        reporter.report(&format!("group '{group}'.{}", field.label()), &reason, "skipped");
        group_clears.push((group.clone(), field));
      }
    }
    for color in color_removals {
      candidate.colors.remove(&color);
    }
    for (group, field) in group_clears {
      if let Some(definition) = candidate.groups.get_mut(&group) {
        clear_field(definition, field);
      }
    }

    let changed = candidate != existing;
    let is_new = !self.themes.contains_key(&name);
    if changed || is_new {
      let context = candidate_context(
        &candidate.colors,
        theme_context.default_colors,
        theme_context.builtin_colors,
        theme_context.is_default,
      );
      let capture_groups = validation_groups(theme_context.active, &candidate);
      if is_default && !self.builtin_captured {
        let (colors, groups) = capture_builtins(&candidate, &context, &capture_groups);
        self.builtin_colors.extend(colors);
        self.builtin_groups = groups;
        self.builtin_captured = true;
      }
      if name == self.active_theme {
        for (group, definition) in &candidate.groups {
          let target = self.groups.entry(group.clone()).or_default();
          merge_definition(target, definition);
        }
      }
      self.themes.insert(name.clone(), candidate);
      if name == self.active_theme || name == "default" {
        let resolved = {
          let context = self.active_color_context();
          resolve_all(&self.groups, &context)?
        };
        self.resolved = resolved;
      }
    }
    Ok((changed || is_new, warnings))
  }

  pub(crate) fn apply_theme(&mut self, name: &str) -> Result<bool, String> {
    let theme = self
      .themes
      .get(name)
      .cloned()
      .ok_or_else(|| format!("unknown style theme '{name}'"))?;
    let mut candidate = self.groups.clone();
    for (group, definition) in &theme.groups {
      let target = candidate.entry(group.clone()).or_default();
      merge_definition(target, definition);
    }
    let context = ColorContext {
      theme_colors: Some(&theme.colors),
      default_colors: self.themes.get("default").map(|theme| &theme.colors),
      builtin_colors: &self.builtin_colors,
    };
    for group in theme.groups.keys() {
      validate_group(&candidate, group, &context)?;
    }
    let resolved = resolve_all(&candidate, &context)?;
    let changed = self.groups != candidate || self.active_theme != name;
    self.groups = candidate;
    self.resolved = resolved;
    self.active_theme = name.to_owned();
    Ok(changed)
  }

  pub(crate) fn resolve(&self, name: &str) -> Style {
    self.resolved.get(name).copied().unwrap_or_default()
  }

  pub(crate) fn resolve_source(&self, source: &StyleSource) -> Style {
    match source {
      StyleSource::Inline(style) => *style,
      StyleSource::Group(name) => self.resolve(name),
    }
  }

  /// Resolves a color name through the active theme, `default`, then builtins.
  pub(crate) fn resolve_color(&self, name: &str) -> Option<Color> {
    resolve_named_color(name, &self.active_color_context(), &mut Vec::new()).ok()
  }

  /// The background for cells that do not set one: the resolved `reset` color.
  ///
  /// Falls back to [`Color::Reset`], which leaves the host terminal's background visible.
  pub(crate) fn default_background(&self) -> Color {
    self.resolve_color("reset").unwrap_or(Color::Reset)
  }

  pub(crate) fn theme_names(&self) -> Vec<String> {
    let mut names: Vec<_> = self.themes.keys().cloned().collect();
    names.sort();
    names
  }

  fn active_color_context(&self) -> ColorContext<'_> {
    ColorContext {
      theme_colors: self
        .themes
        .get(&self.active_theme)
        .map(|theme| &theme.colors),
      default_colors: self.themes.get("default").map(|theme| &theme.colors),
      builtin_colors: &self.builtin_colors,
    }
  }
}

fn validate_name(name: &str, kind: &str) -> Result<(), String> {
  if name.trim().is_empty() {
    Err(format!("{kind} name must not be empty"))
  } else {
    Ok(())
  }
}

/// Blanks `area` like [`ratatui::widgets::Clear`], but fills the cells with
/// `background` instead of the host terminal's default background.
pub(crate) fn clear_to_background(buffer: &mut Buffer, area: Rect, background: Color) {
  let area = area.intersection(*buffer.area());
  for y in area.y..area.bottom() {
    for x in area.x..area.right() {
      let cell = &mut buffer[(x, y)];
      cell.reset();
      cell.set_bg(background);
    }
  }
}

fn builtin_ansi_colors() -> HashMap<String, Color> {
  HashMap::from([
    ("black".to_owned(), Color::Black),
    ("blue".to_owned(), Color::Blue),
    ("cyan".to_owned(), Color::Cyan),
    ("dark_gray".to_owned(), Color::DarkGray),
    ("dark_grey".to_owned(), Color::DarkGray),
    ("gray".to_owned(), Color::Gray),
    ("green".to_owned(), Color::Green),
    ("grey".to_owned(), Color::Gray),
    ("magenta".to_owned(), Color::Magenta),
    ("red".to_owned(), Color::Red),
    ("reset".to_owned(), Color::Reset),
    ("white".to_owned(), Color::White),
    ("yellow".to_owned(), Color::Yellow),
  ])
}

fn candidate_context<'a>(
  colors: &'a HashMap<String, ColorDefinition>,
  default_colors: Option<&'a HashMap<String, ColorDefinition>>,
  builtin_colors: &'a HashMap<String, Color>,
  is_default: bool,
) -> ColorContext<'a> {
  ColorContext {
    theme_colors: Some(colors),
    default_colors: if is_default {
      Some(colors)
    } else {
      default_colors
    },
    builtin_colors,
  }
}

fn validation_groups(
  active: &HashMap<String, StyleDefinition>,
  theme: &ThemeDefinition,
) -> HashMap<String, StyleDefinition> {
  let mut groups = active.clone();
  groups.extend(theme.groups.clone());
  groups
}

fn apply_color_patch(
  candidate: &mut HashMap<String, ColorDefinition>,
  patch: &HashMap<String, Result<ColorDefinition, String>>,
  context: &ThemeContext<'_>,
  reporter: &mut IssueReporter<'_>,
) {
  for (name, value) in patch {
    match value {
      Ok(definition) => {
        candidate.insert(name.clone(), definition.clone());
      }
      Err(reason) => {
        let item = format!("color '{name}'");
        let fallback = if let Some(old) = context.previous.colors.get(name) {
          reporter.report(&item, reason, "kept previous value");
          Some(old.clone())
        } else if let Some(color) = context.builtin_colors.get(name) {
          reporter.report(&item, reason, "used builtin default");
          Some(ColorDefinition::Value(*color))
        } else {
          reporter.report(&item, reason, "skipped");
          None
        };
        if let Some(definition) = fallback {
          candidate.insert(name.clone(), definition);
        } else {
          candidate.remove(name);
        }
      }
    }
  }
}

fn stabilize_colors(
  candidate: &mut ThemeDefinition,
  context: &ThemeContext<'_>,
  reporter: &mut IssueReporter<'_>,
) {
  loop {
    let color_context = candidate_context(
      &candidate.colors,
      context.default_colors,
      context.builtin_colors,
      context.is_default,
    );
    let invalid: Vec<(String, String)> = candidate
      .colors
      .keys()
      .filter_map(|name| {
        resolve_named_color(name, &color_context, &mut Vec::new())
          .err()
          .map(|reason| (name.clone(), reason))
      })
      .collect();
    if invalid.is_empty() {
      return;
    }
    let mut changes = Vec::with_capacity(invalid.len());
    for (name, reason) in invalid {
      let previous_value = context.previous.colors.get(&name);
      let (fallback, outcome) =
        if previous_value.is_some_and(|value| color_definition_is_valid(value, &color_context)) {
          (previous_value.cloned(), "kept previous value")
        } else if let Some(color) = context.builtin_colors.get(&name) {
          (Some(ColorDefinition::Value(*color)), "used builtin default")
        } else {
          (None, "skipped")
        };
      reporter.report(&format!("color '{name}'"), &reason, outcome);
      changes.push((name, fallback));
    }
    for (name, fallback) in changes {
      if let Some(definition) = fallback {
        candidate.colors.insert(name, definition);
      } else {
        candidate.colors.remove(&name);
      }
    }
  }
}

fn apply_group_patch(
  candidate: &mut HashMap<String, StyleDefinition>,
  colors: &HashMap<String, ColorDefinition>,
  patch: &HashMap<String, StyleDefinitionPatch>,
  context: &ThemeContext<'_>,
  reporter: &mut IssueReporter<'_>,
) {
  let color_context =
    candidate_context(colors, context.default_colors, context.builtin_colors, context.is_default);
  for (group_name, definition_patch) in patch {
    let mut definition = candidate.get(group_name).cloned().unwrap_or_default();
    for (field, value) in color_patches(definition_patch) {
      match value {
        Ok(value) => set_color_field(&mut definition, field, Some(value.clone())),
        Err(reason) => {
          let mut groups = context.active.clone();
          groups.extend(candidate.clone());
          let field_context = FieldContext {
            group_name,
            reason,
            groups: &groups,
            previous: context.previous.groups.get(group_name),
            builtin: context.builtin_groups.get(group_name),
          };
          let mut restored = None;
          restore_color_field(&mut restored, field, &field_context, &color_context, reporter);
          set_color_field(&mut definition, field, restored);
        }
      }
    }
    for (field, value) in bool_patches(definition_patch) {
      match value {
        Ok(value) => set_bool_field(&mut definition, field, Some(value.clone())),
        Err(reason) => {
          let mut groups = context.active.clone();
          groups.extend(candidate.clone());
          let field_context = FieldContext {
            group_name,
            reason,
            groups: &groups,
            previous: context.previous.groups.get(group_name),
            builtin: context.builtin_groups.get(group_name),
          };
          let mut restored = None;
          restore_bool_field(&mut restored, field, &field_context, reporter);
          set_bool_field(&mut definition, field, restored);
        }
      }
    }
    candidate.insert(group_name.clone(), definition);
  }
}

fn color_patches(
  patch: &StyleDefinitionPatch,
) -> Vec<(DefinitionField, &Result<ColorSource, String>)> {
  let mut fields = Vec::new();
  if let Some(value) = &patch.fg {
    fields.push((DefinitionField::Fg, value));
  }
  if let Some(value) = &patch.bg {
    fields.push((DefinitionField::Bg, value));
  }
  fields
}

fn bool_patches(
  patch: &StyleDefinitionPatch,
) -> Vec<(DefinitionField, &Result<StyleAttribute<bool>, String>)> {
  let mut fields = Vec::new();
  if let Some(value) = &patch.bold {
    fields.push((DefinitionField::Bold, value));
  }
  if let Some(value) = &patch.italic {
    fields.push((DefinitionField::Italic, value));
  }
  if let Some(value) = &patch.underline {
    fields.push((DefinitionField::Underline, value));
  }
  if let Some(value) = &patch.reverse {
    fields.push((DefinitionField::Reverse, value));
  }
  fields
}

fn stabilize_groups(
  candidate: &mut ThemeDefinition,
  context: &ThemeContext<'_>,
  reporter: &mut IssueReporter<'_>,
) {
  loop {
    let color_context = candidate_context(
      &candidate.colors,
      context.default_colors,
      context.builtin_colors,
      context.is_default,
    );
    let groups = validation_groups(context.active, candidate);
    let mut invalid = Vec::new();
    for group_name in candidate.groups.keys() {
      for (field, reason) in invalid_definition_fields(&groups, &color_context, group_name) {
        invalid.push((group_name.clone(), field, reason));
      }
    }
    if invalid.is_empty() {
      return;
    }
    let mut changes = Vec::with_capacity(invalid.len());
    for (group_name, field, reason) in invalid {
      let field_context = FieldContext {
        group_name: &group_name,
        reason: &reason,
        groups: &groups,
        previous: context.previous.groups.get(&group_name),
        builtin: context.builtin_groups.get(&group_name),
      };
      let restored = match field {
        DefinitionField::Fg | DefinitionField::Bg => {
          let mut value = None;
          restore_color_field(&mut value, field, &field_context, &color_context, reporter);
          FieldRestore::Color(value)
        }
        DefinitionField::Bold
        | DefinitionField::Italic
        | DefinitionField::Underline
        | DefinitionField::Reverse => {
          let mut value = None;
          restore_bool_field(&mut value, field, &field_context, reporter);
          FieldRestore::Bool(value)
        }
      };
      changes.push((group_name, field, restored));
    }
    for (group_name, field, restored) in changes {
      let Some(definition) = candidate.groups.get_mut(&group_name) else {
        continue;
      };
      match (field, restored) {
        (DefinitionField::Fg, FieldRestore::Color(value)) => definition.fg = value,
        (DefinitionField::Bg, FieldRestore::Color(value)) => definition.bg = value,
        (DefinitionField::Bold, FieldRestore::Bool(value)) => definition.bold = value,
        (DefinitionField::Italic, FieldRestore::Bool(value)) => definition.italic = value,
        (DefinitionField::Underline, FieldRestore::Bool(value)) => definition.underline = value,
        (DefinitionField::Reverse, FieldRestore::Bool(value)) => definition.reverse = value,
        _ => unreachable!("field kind and restore kind must agree"),
      }
    }
  }
}

enum FieldRestore {
  Color(Option<ColorSource>),
  Bool(Option<StyleAttribute<bool>>),
}

fn set_color_field(
  definition: &mut StyleDefinition,
  field: DefinitionField,
  value: Option<ColorSource>,
) {
  match field {
    DefinitionField::Fg => definition.fg = value,
    DefinitionField::Bg => definition.bg = value,
    DefinitionField::Bold
    | DefinitionField::Italic
    | DefinitionField::Underline
    | DefinitionField::Reverse => {
      unreachable!("color field helper must receive a color field")
    }
  }
}

fn restore_color_field(
  target: &mut Option<ColorSource>,
  field: DefinitionField,
  context: &FieldContext<'_>,
  color_context: &ColorContext<'_>,
  reporter: &mut IssueReporter<'_>,
) {
  let property = if field == DefinitionField::Fg {
    "fg"
  } else {
    "bg"
  };
  let previous_value = context
    .previous
    .and_then(|definition| color_field(definition, field));
  let (value, outcome) = if previous_value.is_some_and(|value| {
    color_source_is_valid(value, context.groups, color_context, context.group_name, property)
  }) {
    (previous_value.cloned(), "kept previous value")
  } else if let Some(builtin_value) = context
    .builtin
    .and_then(|definition| color_field(definition, field))
  {
    (Some(builtin_value.clone()), "used builtin default")
  } else {
    (None, "skipped")
  };
  reporter.report(
    &format!("group '{}'.{}", context.group_name, field.label()),
    context.reason,
    outcome,
  );
  *target = value;
}

fn restore_bool_field(
  target: &mut Option<StyleAttribute<bool>>,
  field: DefinitionField,
  context: &FieldContext<'_>,
  reporter: &mut IssueReporter<'_>,
) {
  let property = field.label();
  let previous_value = context
    .previous
    .and_then(|definition| bool_field(definition, field));
  let (value, outcome) = if previous_value.is_some_and(|value| {
    bool_attribute_is_valid(value, context.groups, context.group_name, property)
  }) {
    (previous_value.cloned(), "kept previous value")
  } else if let Some(builtin_value) = context
    .builtin
    .and_then(|definition| bool_field(definition, field))
  {
    (Some(builtin_value.clone()), "used builtin default")
  } else {
    (None, "skipped")
  };
  reporter.report(
    &format!("group '{}'.{}", context.group_name, field.label()),
    context.reason,
    outcome,
  );
  *target = value;
}

fn set_bool_field(
  definition: &mut StyleDefinition,
  field: DefinitionField,
  value: Option<StyleAttribute<bool>>,
) {
  match field {
    DefinitionField::Bold => definition.bold = value,
    DefinitionField::Italic => definition.italic = value,
    DefinitionField::Underline => definition.underline = value,
    DefinitionField::Reverse => definition.reverse = value,
    DefinitionField::Fg | DefinitionField::Bg => {
      unreachable!("bool field helper must receive a bool field")
    }
  }
}

fn clear_field(definition: &mut StyleDefinition, field: DefinitionField) {
  match field {
    DefinitionField::Fg => definition.fg = None,
    DefinitionField::Bg => definition.bg = None,
    DefinitionField::Bold => definition.bold = None,
    DefinitionField::Italic => definition.italic = None,
    DefinitionField::Underline => definition.underline = None,
    DefinitionField::Reverse => definition.reverse = None,
  }
}

fn color_field(definition: &StyleDefinition, field: DefinitionField) -> Option<&ColorSource> {
  match field {
    DefinitionField::Fg => definition.fg.as_ref(),
    DefinitionField::Bg => definition.bg.as_ref(),
    _ => None,
  }
}

fn bool_field(
  definition: &StyleDefinition,
  field: DefinitionField,
) -> Option<&StyleAttribute<bool>> {
  match field {
    DefinitionField::Bold => definition.bold.as_ref(),
    DefinitionField::Italic => definition.italic.as_ref(),
    DefinitionField::Underline => definition.underline.as_ref(),
    DefinitionField::Reverse => definition.reverse.as_ref(),
    _ => None,
  }
}

fn merge_definition(target: &mut StyleDefinition, patch: &StyleDefinition) {
  if patch.fg.is_some() {
    target.fg = patch.fg.clone();
  }
  if patch.bg.is_some() {
    target.bg = patch.bg.clone();
  }
  if patch.bold.is_some() {
    target.bold = patch.bold.clone();
  }
  if patch.italic.is_some() {
    target.italic = patch.italic.clone();
  }
  if patch.underline.is_some() {
    target.underline = patch.underline.clone();
  }
  if patch.reverse.is_some() {
    target.reverse = patch.reverse.clone();
  }
}

fn invalid_definition_fields(
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
  group: &str,
) -> Vec<(DefinitionField, String)> {
  let mut invalid = Vec::new();
  for field in DefinitionField::ALL {
    let result = match field {
      DefinitionField::Fg => resolve_color_attribute(groups, context, group, "fg").map(|_| ()),
      DefinitionField::Bg => resolve_color_attribute(groups, context, group, "bg").map(|_| ()),
      DefinitionField::Bold => resolve_bool_attribute(groups, group, "bold").map(|_| ()),
      DefinitionField::Italic => resolve_bool_attribute(groups, group, "italic").map(|_| ()),
      DefinitionField::Underline => resolve_bool_attribute(groups, group, "underline").map(|_| ()),
      DefinitionField::Reverse => resolve_bool_attribute(groups, group, "reverse").map(|_| ()),
    };
    if let Err(reason) = result {
      invalid.push((field, reason));
    }
  }
  invalid
}

fn capture_builtins(
  theme: &ThemeDefinition,
  context: &ColorContext<'_>,
  groups: &HashMap<String, StyleDefinition>,
) -> (HashMap<String, Color>, HashMap<String, StyleDefinition>) {
  let mut colors = HashMap::new();
  for (name, definition) in &theme.colors {
    if let Ok(color) =
      resolve_color_definition(name, definition, ColorScope::Theme, context, &mut Vec::new())
    {
      colors.insert(name.clone(), color);
    }
  }
  let mut style_groups = HashMap::new();
  for name in theme.groups.keys() {
    style_groups.insert(name.clone(), concrete_definition(groups, context, name));
  }
  (colors, style_groups)
}

fn concrete_definition(
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
  group: &str,
) -> StyleDefinition {
  StyleDefinition {
    fg: resolve_color_attribute(groups, context, group, "fg")
      .ok()
      .flatten()
      .map(ColorSource::Value),
    bg: resolve_color_attribute(groups, context, group, "bg")
      .ok()
      .flatten()
      .map(ColorSource::Value),
    bold: resolve_bool_attribute(groups, group, "bold")
      .ok()
      .flatten()
      .map(StyleAttribute::Value),
    italic: resolve_bool_attribute(groups, group, "italic")
      .ok()
      .flatten()
      .map(StyleAttribute::Value),
    underline: resolve_bool_attribute(groups, group, "underline")
      .ok()
      .flatten()
      .map(StyleAttribute::Value),
    reverse: resolve_bool_attribute(groups, group, "reverse")
      .ok()
      .flatten()
      .map(StyleAttribute::Value),
  }
}

fn validate_group(
  groups: &HashMap<String, StyleDefinition>,
  group: &str,
  context: &ColorContext<'_>,
) -> Result<(), String> {
  let Some(definition) = groups.get(group) else {
    return Err(format!("unknown style group '{group}'"));
  };
  for (field, reason) in invalid_definition_fields(groups, context, group) {
    let present = match field {
      DefinitionField::Fg => definition.fg.is_some(),
      DefinitionField::Bg => definition.bg.is_some(),
      DefinitionField::Bold => definition.bold.is_some(),
      DefinitionField::Italic => definition.italic.is_some(),
      DefinitionField::Underline => definition.underline.is_some(),
      DefinitionField::Reverse => definition.reverse.is_some(),
    };
    if present {
      return Err(reason);
    }
  }
  Ok(())
}

fn resolve_all(
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
) -> Result<HashMap<String, Style>, String> {
  groups
    .keys()
    .map(|name| resolve_group(groups, context, name).map(|style| (name.clone(), style)))
    .collect()
}

fn resolve_group(
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
  name: &str,
) -> Result<Style, String> {
  let fg = resolve_color_attribute(groups, context, name, "fg")?;
  let bg = resolve_color_attribute(groups, context, name, "bg")?;
  let bold = resolve_bool_attribute(groups, name, "bold")?.unwrap_or(false);
  let italic = resolve_bool_attribute(groups, name, "italic")?.unwrap_or(false);
  let underline = resolve_bool_attribute(groups, name, "underline")?.unwrap_or(false);
  let reverse = resolve_bool_attribute(groups, name, "reverse")?.unwrap_or(false);

  let mut style = Style {
    fg,
    bg,
    ..Style::default()
  };
  style = if bold {
    style.add_modifier(Modifier::BOLD)
  } else {
    style.remove_modifier(Modifier::BOLD)
  };
  style = if italic {
    style.add_modifier(Modifier::ITALIC)
  } else {
    style.remove_modifier(Modifier::ITALIC)
  };
  style = if underline {
    style.add_modifier(Modifier::UNDERLINED)
  } else {
    style.remove_modifier(Modifier::UNDERLINED)
  };
  style = if reverse {
    style.add_modifier(Modifier::REVERSED)
  } else {
    style.remove_modifier(Modifier::REVERSED)
  };
  Ok(style)
}

fn resolve_color_attribute(
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
  group: &str,
  property: &str,
) -> Result<Option<Color>, String> {
  let mut path = Vec::new();
  resolve_color_attribute_inner(groups, context, group, property, &mut path)
}

fn resolve_color_attribute_inner(
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
  group: &str,
  property: &str,
  path: &mut Vec<String>,
) -> Result<Option<Color>, String> {
  if path.iter().any(|entry| entry == group) {
    path.push(group.to_owned());
    return Err(format!("cyclic style reference for '{property}': {}", path.join(" -> ")));
  }
  let Some(definition) = groups.get(group) else {
    return Err(format!("unknown style group '{group}' referenced by '{property}'"));
  };
  let field = if property == "fg" {
    DefinitionField::Fg
  } else {
    DefinitionField::Bg
  };
  let Some(source) = color_field(definition, field) else {
    return Ok(None);
  };
  path.push(group.to_owned());
  let result = resolve_color_source_inner(groups, context, source, property, path);
  path.pop();
  result
}

fn resolve_color_source_inner(
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
  source: &ColorSource,
  property: &str,
  path: &mut Vec<String>,
) -> Result<Option<Color>, String> {
  match source {
    ColorSource::Value(color) => Ok(Some(*color)),
    ColorSource::Color(name) => resolve_named_color(name, context, &mut Vec::new()).map(Some),
    ColorSource::Group(target) => {
      resolve_color_attribute_inner(groups, context, target, property, path)
    }
  }
}

fn color_source_is_valid(
  source: &ColorSource,
  groups: &HashMap<String, StyleDefinition>,
  context: &ColorContext<'_>,
  group: &str,
  property: &str,
) -> bool {
  let mut path = vec![group.to_owned()];
  resolve_color_source_inner(groups, context, source, property, &mut path).is_ok()
}

fn resolve_bool_attribute(
  groups: &HashMap<String, StyleDefinition>,
  group: &str,
  property: &str,
) -> Result<Option<bool>, String> {
  let mut path = Vec::new();
  resolve_bool_attribute_inner(groups, group, property, &mut path)
}

fn resolve_bool_attribute_inner(
  groups: &HashMap<String, StyleDefinition>,
  group: &str,
  property: &str,
  path: &mut Vec<String>,
) -> Result<Option<bool>, String> {
  if path.iter().any(|entry| entry == group) {
    path.push(group.to_owned());
    return Err(format!("cyclic style reference for '{property}': {}", path.join(" -> ")));
  }
  let Some(definition) = groups.get(group) else {
    return Err(format!("unknown style group '{group}' referenced by '{property}'"));
  };
  let field = match property {
    "bold" => DefinitionField::Bold,
    "italic" => DefinitionField::Italic,
    "underline" => DefinitionField::Underline,
    _ => DefinitionField::Reverse,
  };
  let Some(attribute) = bool_field(definition, field) else {
    return Ok(None);
  };
  path.push(group.to_owned());
  let result = resolve_bool_attribute_value(groups, attribute, property, path);
  path.pop();
  result
}

fn resolve_bool_attribute_value(
  groups: &HashMap<String, StyleDefinition>,
  attribute: &StyleAttribute<bool>,
  property: &str,
  path: &mut Vec<String>,
) -> Result<Option<bool>, String> {
  match attribute {
    StyleAttribute::Value(value) => Ok(Some(*value)),
    StyleAttribute::Reference(target) => {
      resolve_bool_attribute_inner(groups, target, property, path)
    }
  }
}

fn bool_attribute_is_valid(
  attribute: &StyleAttribute<bool>,
  groups: &HashMap<String, StyleDefinition>,
  group: &str,
  property: &str,
) -> bool {
  let mut path = vec![group.to_owned()];
  resolve_bool_attribute_value(groups, attribute, property, &mut path).is_ok()
}

fn resolve_named_color(
  name: &str,
  context: &ColorContext<'_>,
  path: &mut Vec<(ColorScope, String)>,
) -> Result<Color, String> {
  if let Some(definition) = context.theme_colors.and_then(|colors| colors.get(name)) {
    return resolve_color_definition(name, definition, ColorScope::Theme, context, path);
  }
  resolve_color_in_scope(name, ColorScope::Default, context, path)
}

fn resolve_color_in_scope(
  name: &str,
  scope: ColorScope,
  context: &ColorContext<'_>,
  path: &mut Vec<(ColorScope, String)>,
) -> Result<Color, String> {
  let colors = match scope {
    ColorScope::Theme => context.theme_colors,
    ColorScope::Default => context.default_colors,
  };
  if let Some(definition) = colors.and_then(|colors| colors.get(name)) {
    return resolve_color_definition(name, definition, scope, context, path);
  }
  context
    .builtin_colors
    .get(name)
    .copied()
    .ok_or_else(|| format!("unknown color '{name}'"))
}

fn resolve_color_definition(
  name: &str,
  definition: &ColorDefinition,
  scope: ColorScope,
  context: &ColorContext<'_>,
  path: &mut Vec<(ColorScope, String)>,
) -> Result<Color, String> {
  let key = (scope, name.to_owned());
  if path.contains(&key) {
    path.push(key);
    return Err(format!("cyclic color reference: {}", describe_color_path(path)));
  }
  path.push(key);
  let result = match definition {
    ColorDefinition::Value(color) => Ok(*color),
    ColorDefinition::Reference(target) => match scope {
      ColorScope::Theme => resolve_named_color(target, context, path),
      ColorScope::Default => resolve_color_in_scope(target, scope, context, path),
    },
  };
  path.pop();
  result
}

fn color_definition_is_valid(definition: &ColorDefinition, context: &ColorContext<'_>) -> bool {
  match definition {
    ColorDefinition::Value(_) => true,
    ColorDefinition::Reference(name) => resolve_named_color(name, context, &mut Vec::new()).is_ok(),
  }
}

fn describe_color_path(path: &[(ColorScope, String)]) -> String {
  path
    .iter()
    .map(|(scope, name)| format!("{scope_label}:{name}", scope_label = scope.label()))
    .collect::<Vec<_>>()
    .join(" -> ")
}
