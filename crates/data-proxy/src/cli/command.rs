//! A commander@12-compatible subset: option/argument parsing (including
//! multi-character short flags such as `-pkf`), `.env()` option defaults,
//! subcommand dispatch, the implicit `help` command, error messages with
//! suggestions, and the default help layout with word wrapping.

use std::collections::HashMap;
use std::sync::LazyLock;

#[derive(Debug, Clone, PartialEq)]
pub enum OptionValue {
	Str(String),
	Bool(bool),
}

#[derive(Debug, Clone)]
pub struct OptionDef {
	pub flags: String,
	pub description: String,
	short: Option<String>,
	long: Option<String>,
	takes_value: bool,
	default: Option<OptionValue>,
	env: Option<String>,
}

impl OptionDef {
	pub fn new(flags: &str, description: impl Into<String>) -> OptionDef {
		// commander's `splitOptionFlags`
		let mut parts = flags.split([' ', '|', ',']).filter(|p| !p.is_empty()).collect::<Vec<_>>();
		let mut short = None;
		if parts.len() > 1 && !parts[1].starts_with(['[', '<']) {
			short = Some(parts.remove(0).to_string());
		}
		let mut long = parts.first().map(|p| p.to_string());
		if short.is_none() && long.as_deref().is_some_and(|l| l.len() == 2 && l.starts_with('-') && !l.starts_with("--")) {
			short = long.take();
		}
		OptionDef {
			flags: flags.to_string(),
			description: description.into(),
			short,
			long,
			takes_value: flags.contains('<'),
			default: None,
			env: None,
		}
	}

	pub fn default_str(mut self, value: impl Into<String>) -> Self {
		self.default = Some(OptionValue::Str(value.into()));
		self
	}

	pub fn default_bool(mut self, value: bool) -> Self {
		self.default = Some(OptionValue::Bool(value));
		self
	}

	pub fn env(mut self, name: &str) -> Self {
		self.env = Some(name.to_string());
		self
	}

	fn is(&self, arg: &str) -> bool {
		self.short.as_deref() == Some(arg) || self.long.as_deref() == Some(arg)
	}

	/// The key options are stored under: the long flag without dashes.
	pub fn name(&self) -> String {
		self.long.as_deref().or(self.short.as_deref()).unwrap_or("").trim_start_matches('-').to_string()
	}

	fn help_description(&self) -> String {
		let mut extra = Vec::new();
		if let Some(default) = &self.default {
			match default {
				OptionValue::Str(s) if self.takes_value => extra.push(format!("default: {}", crate::js::json::quote(s))),
				OptionValue::Bool(b) if !self.takes_value => extra.push(format!("default: {b}")),
				_ => {}
			}
		}
		if let Some(env) = &self.env {
			extra.push(format!("env: {env}"));
		}
		if extra.is_empty() {
			self.description.clone()
		} else {
			format!("{} ({})", self.description, extra.join(", "))
		}
	}
}

#[derive(Debug, Clone)]
pub struct ArgDef {
	pub name: String,
	pub description: String,
	pub required: bool,
}

#[derive(Debug, Clone)]
pub struct CommandDef {
	pub name: String,
	pub description: String,
	pub options: Vec<OptionDef>,
	pub args: Vec<ArgDef>,
	pub subcommands: Vec<CommandDef>,
	pub version: Option<String>,
	pub help_option: OptionDef,
	pub after_help: Option<String>,
}

impl CommandDef {
	pub fn new(name: &str) -> CommandDef {
		CommandDef {
			name: name.to_string(),
			description: String::new(),
			options: Vec::new(),
			args: Vec::new(),
			subcommands: Vec::new(),
			version: None,
			help_option: OptionDef::new("-h, --help", "display help for command"),
			after_help: None,
		}
	}

	pub fn description(mut self, description: &str) -> Self {
		self.description = description.to_string();
		self
	}

	pub fn option(mut self, option: OptionDef) -> Self {
		self.options.push(option);
		self
	}

	pub fn argument(mut self, spec: &str, description: &str) -> Self {
		let required = spec.starts_with('<');
		self.args.push(ArgDef { name: spec[1..spec.len() - 1].to_string(), description: description.to_string(), required });
		self
	}

	pub fn version(mut self, version: &str) -> Self {
		self.version = Some(version.to_string());
		self.options.insert(0, OptionDef::new("-V, --version", "output the version number"));
		self
	}

	pub fn help_description(mut self, description: &str) -> Self {
		self.help_option.description = description.to_string();
		self
	}

	pub fn after_help(mut self, text: &str) -> Self {
		self.after_help = Some(text.to_string());
		self
	}

	pub fn subcommand(mut self, command: CommandDef) -> Self {
		self.subcommands.push(command);
		self
	}

	fn find_option(&self, arg: &str) -> Option<&OptionDef> {
		self.options.iter().find(|o| o.is(arg))
	}

	fn find_command(&self, name: &str) -> Option<&CommandDef> {
		self.subcommands.iter().find(|c| c.name == name)
	}

	fn has_help_command(&self) -> bool {
		!self.subcommands.is_empty()
	}

	fn usage(&self) -> String {
		// The help option always exists, so `[options]` is always shown.
		let mut parts = vec!["[options]".to_string()];
		if !self.subcommands.is_empty() {
			parts.push("[command]".to_string());
		}
		parts.extend(self.args.iter().map(human_readable_arg_name));
		parts.join(" ")
	}
}

fn human_readable_arg_name(arg: &ArgDef) -> String {
	if arg.required {
		format!("<{}>", arg.name)
	} else {
		format!("[{}]", arg.name)
	}
}

/// The values a command action receives.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Matches {
	/// Path of subcommand names (`["run"]`).
	pub command: Vec<String>,
	pub options: HashMap<String, OptionValue>,
	/// Declared arguments in order (`None` when an optional one is absent).
	pub args: Vec<Option<String>>,
}

impl Matches {
	pub fn str(&self, name: &str) -> Option<String> {
		match self.options.get(name) {
			Some(OptionValue::Str(s)) => Some(s.clone()),
			_ => None,
		}
	}

	pub fn flag(&self, name: &str) -> bool {
		matches!(self.options.get(name), Some(OptionValue::Bool(true)))
	}

	pub fn arg(&self, index: usize) -> Option<String> {
		self.args.get(index).cloned().flatten()
	}
}

/// Result of parsing: either run an action or print and exit.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
	Action(Matches),
	Exit { code: i32, stdout: String, stderr: String },
}

/// Terminal widths used for help wrapping (`process.stdout.columns` when a
/// TTY, otherwise 80).
#[derive(Debug, Clone, Copy)]
pub struct HelpWidths {
	pub stdout: Option<usize>,
	pub stderr: Option<usize>,
}

struct Parser<'a> {
	program: &'a CommandDef,
	program_name: String,
	widths: HelpWidths,
	env: &'a dyn Fn(&str) -> Option<String>,
}

enum Flow {
	Done(Outcome),
}

type Step<T> = Result<T, Flow>;

impl Parser<'_> {
	fn error(&self, message: String) -> Flow {
		Flow::Done(Outcome::Exit { code: 1, stdout: String::new(), stderr: format!("{message}\n") })
	}

	fn help(&self, path: &[&CommandDef], error: bool) -> Flow {
		let width = if error { self.widths.stderr } else { self.widths.stdout }.unwrap_or(80);
		let mut text = format_help(path, &self.program_name, width);
		if let Some(after) = &path.last().expect("non-empty path").after_help {
			text.push_str(after);
			text.push('\n');
		}
		Flow::Done(if error {
			Outcome::Exit { code: 1, stdout: String::new(), stderr: text }
		} else {
			Outcome::Exit { code: 0, stdout: text, stderr: String::new() }
		})
	}

	/// `parseOptions`: returns `(operands, unknown)`.
	fn parse_options(
		&self,
		cmd: &CommandDef,
		argv: Vec<String>,
		values: &mut HashMap<String, (OptionValue, bool)>,
	) -> Step<(Vec<String>, Vec<String>)> {
		let mut operands = Vec::new();
		let mut unknown: Vec<String> = Vec::new();
		let mut dest_unknown = false;
		let mut args: std::collections::VecDeque<String> = argv.into();
		let maybe_option = |arg: &str| arg.len() > 1 && arg.starts_with('-');

		while let Some(arg) = args.pop_front() {
			if arg == "--" {
				if dest_unknown {
					unknown.push(arg);
					unknown.extend(args.drain(..));
				} else {
					operands.extend(args.drain(..));
				}
				break;
			}

			if maybe_option(&arg) {
				if let Some(option) = cmd.find_option(&arg) {
					if option.takes_value {
						let Some(value) = args.pop_front() else {
							return Err(self.error(format!("error: option '{}' argument missing", option.flags)));
						};
						self.emit(cmd, option, Some(value), values)?;
					} else {
						self.emit(cmd, option, None, values)?;
					}
					continue;
				}
			}

			let mut chars = arg.chars();
			if arg.chars().count() > 2 && chars.next() == Some('-') && chars.next() != Some('-') {
				let short: String = arg.chars().take(2).collect();
				if let Some(option) = cmd.find_option(&short) {
					let rest: String = arg.chars().skip(2).collect();
					if option.takes_value {
						self.emit(cmd, option, Some(rest), values)?;
					} else {
						self.emit(cmd, option, None, values)?;
						args.push_front(format!("-{rest}"));
					}
					continue;
				}
			}

			if let Some(rest) = arg.strip_prefix("--") {
				if let Some(eq) = rest.find('=').filter(|&i| i > 0) {
					if let Some(option) = cmd.find_option(&arg[..eq + 2]) {
						if option.takes_value {
							self.emit(cmd, option, Some(rest[eq + 1..].to_string()), values)?;
							continue;
						}
					}
				}
			}

			if maybe_option(&arg) {
				dest_unknown = true;
			}
			if dest_unknown {
				unknown.push(arg);
			} else {
				operands.push(arg);
			}
		}

		Ok((operands, unknown))
	}

	fn emit(
		&self,
		cmd: &CommandDef,
		option: &OptionDef,
		value: Option<String>,
		values: &mut HashMap<String, (OptionValue, bool)>,
	) -> Step<()> {
		if option.name() == "version" {
			if let Some(version) = &cmd.version {
				return Err(Flow::Done(Outcome::Exit { code: 0, stdout: format!("{version}\n"), stderr: String::new() }));
			}
		}
		let value = match value {
			Some(v) => OptionValue::Str(v),
			None => OptionValue::Bool(true),
		};
		values.insert(option.name(), (value, true));
		Ok(())
	}

	fn suggest_option(&self, path: &[&CommandDef], flag: &str) -> String {
		if !flag.starts_with("--") {
			return String::new();
		}
		let mut candidates = Vec::new();
		for cmd in path.iter().rev() {
			for option in cmd.options.iter().chain(std::iter::once(&cmd.help_option)) {
				if let Some(long) = &option.long {
					candidates.push(long.clone());
				}
			}
		}
		suggest_similar(flag, &candidates)
	}

	fn parse_command(&self, path: Vec<&CommandDef>, operands: Vec<String>, unknown: Vec<String>) -> Step<Outcome> {
		let cmd = *path.last().expect("non-empty path");
		let mut values: HashMap<String, (OptionValue, bool)> = HashMap::new();
		let (parsed_operands, parsed_unknown) = self.parse_options(cmd, unknown, &mut values)?;

		for option in &cmd.options {
			let from_cli = values.get(&option.name()).is_some_and(|(_, cli)| *cli);
			if from_cli {
				continue;
			}
			if let Some(value) = option.env.as_deref().and_then(|name| (self.env)(name)) {
				values.insert(option.name(), (OptionValue::Str(value), false));
			} else if let Some(default) = &option.default {
				values.insert(option.name(), (default.clone(), false));
			}
		}

		let operands: Vec<String> = operands.into_iter().chain(parsed_operands).collect();
		let all_args_empty = operands.is_empty() && parsed_unknown.is_empty();

		if let Some(sub) = operands.first().and_then(|name| cmd.find_command(name)) {
			let mut sub_path = path.clone();
			sub_path.push(sub);
			return self.parse_command(sub_path, operands[1..].to_vec(), parsed_unknown);
		}
		if cmd.has_help_command() && operands.first().map(String::as_str) == Some("help") {
			return match operands.get(1) {
				None => Err(self.help(&path, false)),
				Some(name) => match cmd.find_command(name) {
					Some(sub) => {
						let mut sub_path = path.clone();
						sub_path.push(sub);
						Err(self.help(&sub_path, false))
					}
					None => Err(self.unknown_command(cmd, name)),
				},
			};
		}
		let is_action = cmd.subcommands.is_empty();
		if !is_action && all_args_empty {
			return Err(self.help(&path, true));
		}
		if parsed_unknown.iter().any(|arg| cmd.help_option.is(arg)) {
			return Err(self.help(&path, false));
		}

		if is_action {
			if let Some(flag) = parsed_unknown.first() {
				return Err(self.error(format!("error: unknown option '{flag}'{}", self.suggest_option(&path, flag))));
			}
			let mut args = Vec::new();
			for (index, declared) in cmd.args.iter().enumerate() {
				let value = operands.get(index).cloned();
				if declared.required && value.is_none() {
					return Err(self.error(format!("error: missing required argument '{}'", declared.name)));
				}
				args.push(value);
			}
			return Ok(Outcome::Action(Matches {
				command: path.iter().skip(1).map(|c| c.name.clone()).collect(),
				options: values.into_iter().map(|(k, (v, _))| (k, v)).collect(),
				args,
			}));
		}

		if let Some(name) = operands.first() {
			return Err(self.unknown_command(cmd, name));
		}
		if let Some(flag) = parsed_unknown.first() {
			return Err(self.error(format!("error: unknown option '{flag}'{}", self.suggest_option(&path, flag))));
		}
		Err(self.help(&path, true))
	}

	fn unknown_command(&self, cmd: &CommandDef, name: &str) -> Flow {
		let mut candidates: Vec<String> = cmd.subcommands.iter().map(|c| c.name.clone()).collect();
		candidates.push("help".into());
		self.error(format!("error: unknown command '{name}'{}", suggest_similar(name, &candidates)))
	}
}

/// Parses `argv` (without the executable) against `program`.
pub fn parse(
	program: &CommandDef,
	program_name: &str,
	argv: Vec<String>,
	widths: HelpWidths,
	env: &dyn Fn(&str) -> Option<String>,
) -> Outcome {
	let parser = Parser { program, program_name: program_name.to_string(), widths, env };
	match parser.parse_command(vec![parser.program], Vec::new(), argv) {
		Ok(outcome) => outcome,
		Err(Flow::Done(outcome)) => outcome,
	}
}

/// Damerau-Levenshtein distance capped like commander's `editDistance`.
fn edit_distance(a: &[char], b: &[char]) -> usize {
	const MAX_DISTANCE: usize = 3;
	if a.len().abs_diff(b.len()) > MAX_DISTANCE {
		return a.len().max(b.len());
	}
	let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
	for (i, row) in d.iter_mut().enumerate() {
		row[0] = i;
	}
	for j in 0..=b.len() {
		d[0][j] = j;
	}
	for j in 1..=b.len() {
		for i in 1..=a.len() {
			let cost = usize::from(a[i - 1] != b[j - 1]);
			d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
			if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
				d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
			}
		}
	}
	d[a.len()][b.len()]
}

/// commander's `suggestSimilar`.
pub fn suggest_similar(word: &str, candidates: &[String]) -> String {
	let mut unique: Vec<String> = Vec::new();
	for candidate in candidates {
		if !unique.contains(candidate) {
			unique.push(candidate.clone());
		}
	}
	let searching_options = word.starts_with("--");
	let (word, unique): (String, Vec<String>) = if searching_options {
		(word[2..].to_string(), unique.into_iter().map(|c| c.get(2..).unwrap_or("").to_string()).collect())
	} else {
		(word.to_string(), unique)
	};
	let word_chars: Vec<char> = word.chars().collect();

	let mut similar: Vec<String> = Vec::new();
	let mut best_distance = 3usize;
	for candidate in unique {
		let candidate_chars: Vec<char> = candidate.chars().collect();
		if candidate_chars.len() <= 1 {
			continue;
		}
		let distance = edit_distance(&word_chars, &candidate_chars);
		let length = word_chars.len().max(candidate_chars.len());
		let similarity = (length as f64 - distance as f64) / length as f64;
		if similarity > 0.4 {
			if distance < best_distance {
				best_distance = distance;
				similar = vec![candidate];
			} else if distance == best_distance {
				similar.push(candidate);
			}
		}
	}
	similar.sort();
	if searching_options {
		similar = similar.into_iter().map(|c| format!("--{c}")).collect();
	}
	match similar.len() {
		0 => String::new(),
		1 => format!("\n(Did you mean {}?)", similar[0]),
		_ => format!("\n(Did you mean one of {}?)", similar.join(", ")),
	}
}

static MANUAL_INDENT: LazyLock<regex::Regex> = LazyLock::new(|| {
	regex::Regex::new("\n[ \\f\\t\\v\u{a0}\u{1680}\u{2000}-\u{200a}\u{202f}\u{205f}\u{3000}\u{feff}]+").expect("valid regex")
});

/// commander's `Help.wrap`.
pub fn wrap(text: &str, width: usize, indent: usize) -> String {
	if MANUAL_INDENT.is_match(text) {
		return text.to_string();
	}
	let column_width = width as isize - indent as isize;
	if column_width < 40 {
		return text.to_string();
	}
	let leading: String = text.chars().take(indent).collect();
	let column_text: String = text.chars().skip(indent).collect::<String>().replacen("\r\n", "\n", 1);
	let indent_string = " ".repeat(indent);
	let breaks = r"\s\x{200B}";
	let pattern = format!(r"\n|.{{1,{}}}([{breaks}]|$)|[^{breaks}]+?([{breaks}]|$)", column_width - 1);
	let regex = regex::Regex::new(&pattern).expect("valid wrap regex");
	let lines: Vec<String> = regex
		.find_iter(&column_text)
		.enumerate()
		.map(|(i, m)| {
			let line = m.as_str();
			if line == "\n" {
				String::new()
			} else {
				format!("{}{}", if i > 0 { indent_string.as_str() } else { "" }, line.trim_end())
			}
		})
		.collect();
	format!("{leading}{}", lines.join("\n"))
}

fn subcommand_term(cmd: &CommandDef) -> String {
	let args: Vec<String> = cmd.args.iter().map(human_readable_arg_name).collect();
	let mut term = cmd.name.clone();
	if !cmd.options.is_empty() {
		term.push_str(" [options]");
	}
	if !args.is_empty() {
		term.push(' ');
		term.push_str(&args.join(" "));
	}
	term
}

/// commander's `Help.formatHelp`.
pub fn format_help(path: &[&CommandDef], program_name: &str, help_width: usize) -> String {
	let cmd = *path.last().expect("non-empty path");

	let mut options: Vec<(String, String)> =
		cmd.options.iter().map(|o| (o.flags.clone(), o.help_description())).collect();
	options.push((cmd.help_option.flags.clone(), cmd.help_option.description.clone()));
	let arguments: Vec<(String, String)> = if cmd.args.iter().any(|a| !a.description.is_empty()) {
		cmd.args.iter().map(|a| (a.name.clone(), a.description.clone())).collect()
	} else {
		Vec::new()
	};
	let mut commands: Vec<(String, String)> =
		cmd.subcommands.iter().map(|c| (subcommand_term(c), c.description.clone())).collect();
	if cmd.has_help_command() {
		commands.push(("help [command]".into(), "display help for command".into()));
	}

	let term_width = options
		.iter()
		.chain(&arguments)
		.chain(&commands)
		.map(|(term, _)| term.chars().count())
		.max()
		.unwrap_or(0);
	let format_item = |(term, description): &(String, String)| {
		if description.is_empty() {
			return term.clone();
		}
		let padded = format!("{term:<width$}{description}", width = term_width + 2);
		wrap(&padded, help_width.saturating_sub(2), term_width + 2)
	};
	let format_list = |items: &[(String, String)]| {
		items.iter().map(format_item).collect::<Vec<_>>().join("\n").lines().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n")
	};

	let ancestors: Vec<&str> =
		std::iter::once(program_name).chain(path.iter().skip(1).take(path.len().saturating_sub(2)).map(|c| c.name.as_str())).collect();
	let name = if path.len() == 1 { program_name.to_string() } else { format!("{} {}", ancestors.join(" "), cmd.name) };
	let mut output = vec![format!("Usage: {name} {}", cmd.usage()), String::new()];
	if !cmd.description.is_empty() {
		output.push(wrap(&cmd.description, help_width, 0));
		output.push(String::new());
	}
	if !arguments.is_empty() {
		output.extend(["Arguments:".to_string(), format_list(&arguments), String::new()]);
	}
	output.extend(["Options:".to_string(), format_list(&options), String::new()]);
	if !commands.is_empty() {
		output.extend(["Commands:".to_string(), format_list(&commands), String::new()]);
	}
	output.join("\n")
}

#[cfg(test)]
mod tests {
	use super::*;

	fn program() -> CommandDef {
		CommandDef::new("dataproxy")
			.description("SEDA Data Proxy CLI")
			.version("7.5.4")
			.help_description("Display this help")
			.after_help("\r")
			.subcommand(
				CommandDef::new("run")
					.description("Run")
					.option(OptionDef::new("-c, --config <string>", "Path").default_str("./config.json").env("DATA_PROXY_CONFIG"))
					.option(OptionDef::new("-p, --port <number>", "Port").default_str("5384"))
					.option(OptionDef::new("-pkf, --private-key-file <string>", "Key"))
					.option(OptionDef::new("-dbg, --debug", "Debug").default_bool(false))
					.option(OptionDef::new("-dp, --disable-proof", "No proof").default_bool(false))
					.option(OptionDef::new("--skip-registration-check", "Skip").default_bool(false)),
			)
			.subcommand(
				CommandDef::new("register")
					.description("Register")
					.argument("<admin-address>", "Admin")
					.argument("<fee>", "Fee")
					.option(OptionDef::new("--memo <string>", "Memo")),
			)
	}

	fn run(args: &[&str]) -> Outcome {
		run_env(args, &|_| None)
	}

	fn run_env(args: &[&str], env: &dyn Fn(&str) -> Option<String>) -> Outcome {
		parse(&program(), "dataproxy", args.iter().map(|s| s.to_string()).collect(), HelpWidths { stdout: None, stderr: None }, env)
	}

	fn action(args: &[&str]) -> Matches {
		match run(args) {
			Outcome::Action(m) => m,
			other => panic!("expected action, got {other:?}"),
		}
	}

	fn stderr(outcome: Outcome) -> String {
		match outcome {
			Outcome::Exit { stderr, .. } => stderr,
			other => panic!("expected exit, got {other:?}"),
		}
	}

	#[test]
	fn parses_multi_char_short_flags_and_values() {
		let m = action(&["run", "-dbg", "-dp", "-pkf", "key.json", "--port=1234", "-cfoo.json"]);
		assert_eq!(m.command, vec!["run"]);
		assert!(m.flag("debug") && m.flag("disable-proof") && !m.flag("skip-registration-check"));
		assert_eq!(m.str("private-key-file").as_deref(), Some("key.json"));
		assert_eq!(m.str("port").as_deref(), Some("1234"));
		assert_eq!(m.str("config").as_deref(), Some("foo.json"));
	}

	#[test]
	fn defaults_and_env() {
		let m = action(&["run"]);
		assert_eq!(m.str("config").as_deref(), Some("./config.json"));
		assert_eq!(m.str("port").as_deref(), Some("5384"));
		assert_eq!(m.str("private-key-file"), None);
		let env = |k: &str| (k == "DATA_PROXY_CONFIG").then(|| "env.json".to_string());
		let Outcome::Action(m) = run_env(&["run"], &env) else { panic!() };
		assert_eq!(m.str("config").as_deref(), Some("env.json"));
		let Outcome::Action(m) = run_env(&["run", "-c", "cli.json"], &env) else { panic!() };
		assert_eq!(m.str("config").as_deref(), Some("cli.json"));
	}

	#[test]
	fn arguments_and_errors() {
		let m = action(&["register", "seda1x", "5", "--memo", "hi"]);
		assert_eq!(m.args, vec![Some("seda1x".to_string()), Some("5".to_string())]);
		assert_eq!(m.str("memo").as_deref(), Some("hi"));
		assert_eq!(stderr(run(&["register"])), "error: missing required argument 'admin-address'\n");
		assert_eq!(stderr(run(&["run", "--confg", "x"])), "error: unknown option '--confg'\n(Did you mean --config?)\n");
		assert_eq!(stderr(run(&["run", "-x"])), "error: unknown option '-x'\n");
		assert_eq!(stderr(run(&["foo"])), "error: unknown command 'foo'\n");
		assert_eq!(stderr(run(&["rnu"])), "error: unknown command 'rnu'\n(Did you mean run?)\n");
		assert_eq!(stderr(run(&["run", "-c"])), "error: option '-c, --config <string>' argument missing\n");
		assert_eq!(stderr(run(&["--nope"])), "error: unknown option '--nope'\n");
	}

	#[test]
	fn version_and_help() {
		assert_eq!(run(&["-V"]), Outcome::Exit { code: 0, stdout: "7.5.4\n".into(), stderr: String::new() });
		let Outcome::Exit { code, stderr, .. } = run(&[]) else { panic!() };
		assert_eq!(code, 1);
		assert!(stderr.starts_with("Usage: dataproxy [options] [command]\n\nSEDA Data Proxy CLI\n"));
		assert!(stderr.ends_with("  help [command]                            display help for command\n\r\n"), "{stderr:?}");
		let Outcome::Exit { code, stdout, .. } = run(&["run", "--bogus", "-h"]) else { panic!() };
		assert_eq!(code, 0);
		assert!(stdout.starts_with("Usage: dataproxy run [options]\n"));
		assert_eq!(run(&["help", "run"]), run(&["run", "--help"]));
	}

	#[test]
	fn wraps_like_commander() {
		let text = format!("{:<35}{}", "-pkf, --private-key-file <string>", "Path where to create the private key json (default: \"./data-proxy-private-key.json\")");
		assert_eq!(
			wrap(&text, 78, 35),
			"-pkf, --private-key-file <string>  Path where to create the private key json\n                                   (default: \"./data-proxy-private-key.json\")"
		);
		assert_eq!(wrap("short", 78, 40), "short");
	}
}
