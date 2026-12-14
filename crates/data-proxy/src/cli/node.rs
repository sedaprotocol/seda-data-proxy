//! Small Node.js runtime equivalents used by the CLI, logger and dotenvx.

use std::io::IsTerminal;
use std::path::{Component, Path, PathBuf};

/// `os.homedir()`
pub fn home_dir() -> PathBuf {
	std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// `path.resolve(p)`: absolute, with `.`/`..` segments collapsed (symlinks are
/// not resolved; the cwd is the OS-reported one).
pub fn path_resolve(p: impl AsRef<Path>) -> PathBuf {
	let p = p.as_ref();
	let joined = if p.is_absolute() {
		p.to_path_buf()
	} else {
		std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(p)
	};
	normalize(&joined)
}

/// `path.join(a, b)` for an absolute `a`.
pub fn path_join(a: impl AsRef<Path>, b: &str) -> PathBuf {
	normalize(&a.as_ref().join(b.trim_start_matches('/')))
}

fn normalize(path: &Path) -> PathBuf {
	let mut out = PathBuf::new();
	for component in path.components() {
		match component {
			Component::CurDir => {}
			Component::ParentDir => {
				out.pop();
			}
			other => out.push(other.as_os_str()),
		}
	}
	if out.as_os_str().is_empty() {
		out.push("/");
	}
	out
}

pub fn stdout_is_tty() -> bool {
	std::io::stdout().is_terminal()
}

/// `process.stdout.columns` when stdout is a TTY.
pub fn stdout_columns() -> Option<usize> {
	columns(libc::STDOUT_FILENO)
}

/// `process.stderr.columns` when stderr is a TTY.
pub fn stderr_columns() -> Option<usize> {
	columns(libc::STDERR_FILENO)
}

fn columns(fd: libc::c_int) -> Option<usize> {
	// SAFETY: isatty/TIOCGWINSZ only inspect the fd and write into `size`.
	unsafe {
		if libc::isatty(fd) != 1 {
			return None;
		}
		let mut size: libc::winsize = std::mem::zeroed();
		if libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) == 0 && size.ws_col > 0 {
			return Some(usize::from(size.ws_col));
		}
	}
	None
}

/// Node's `tty.WriteStream.prototype.getColorDepth()` (environment based, it
/// does not look at whether the stream is a TTY).
pub fn color_depth() -> u8 {
	color_depth_from(&|key| std::env::var(key).ok())
}

pub fn color_depth_from(env: &dyn Fn(&str) -> Option<String>) -> u8 {
	if let Some(force) = env("FORCE_COLOR") {
		return match force.as_str() {
			"" | "1" | "true" => 4,
			"2" => 8,
			"3" => 24,
			_ => 1,
		};
	}
	if env("NODE_DISABLE_COLORS").is_some() || env("NO_COLOR").is_some() || env("TERM").as_deref() == Some("dumb") {
		return 1;
	}
	if env("TMUX").is_some() {
		return 24;
	}
	if env("CI").is_some() {
		let known = ["APPVEYOR", "BUILDKITE", "CIRCLECI", "DRONE", "GITHUB_ACTIONS", "GITLAB_CI", "TRAVIS"];
		if known.iter().any(|name| env(name).is_some()) || env("CI_NAME").as_deref() == Some("codeship") {
			return 8;
		}
		return 1;
	}
	if env("TEAMCITY_VERSION").is_some() {
		return 4;
	}
	match env("TERM_PROGRAM").as_deref() {
		Some("iTerm.app") => {
			let major = env("TERM_PROGRAM_VERSION").and_then(|v| v.split('.').next().and_then(|m| m.parse::<u32>().ok()));
			return if major.is_some_and(|m| m >= 3) { 24 } else { 8 };
		}
		Some("HyperTerm") | Some("MacTerm") => return 24,
		Some("Apple_Terminal") => return 8,
		_ => {}
	}
	if matches!(env("COLORTERM").as_deref(), Some("truecolor") | Some("24bit")) {
		return 24;
	}
	if let Some(term) = env("TERM") {
		if term.contains("truecolor") {
			return 24;
		}
		if term.starts_with("xterm-256") || term.ends_with("-256color") || term.ends_with("-256") {
			return 8;
		}
		let term = term.to_lowercase();
		let basic = [
			"eterm", "cons25", "console", "cygwin", "dtterm", "gnome", "hurd", "jfbterm", "konsole", "kterm", "mlterm",
			"mosh", "putty", "st", "terminator", "xterm",
		];
		if basic.contains(&term.as_str())
			|| ["ansi", "color", "linux", "direct", "rxvt", "screen", "vt100", "vt220", "xterm"]
				.iter()
				.any(|prefix| term.starts_with(prefix))
		{
			return 4;
		}
	}
	if env("COLORTERM").is_some() {
		return 4;
	}
	1
}

/// A Node `fs` error (`ErrnoException`).
#[derive(Debug, Clone)]
pub struct FsError {
	pub errno: i32,
	pub code: String,
	pub syscall: &'static str,
	pub path: Option<String>,
	description: String,
}

impl FsError {
	/// `${code}: ${description}, ${syscall} '${path}'`, the `message`.
	pub fn message(&self) -> String {
		match &self.path {
			Some(path) => format!("{}: {}, {} '{}'", self.code, self.description, self.syscall, path),
			None => format!("{}: {}, {}", self.code, self.description, self.syscall),
		}
	}

	/// `JSON.stringify(error)`: only the own enumerable properties.
	pub fn to_json(&self) -> crate::js::json::Value {
		let mut object = crate::js_object! {
			"errno" => f64::from(self.errno),
			"code" => self.code.as_str(),
			"syscall" => self.syscall,
		};
		if let Some(path) = &self.path {
			object.insert("path", path.as_str().into());
		}
		object.into()
	}

	/// The `@effect/platform` `SystemError` reason.
	pub fn effect_reason(&self) -> &'static str {
		match self.code.as_str() {
			"ENOENT" => "NotFound",
			"EACCES" => "PermissionDenied",
			"EEXIST" => "AlreadyExists",
			"EISDIR" | "ENOTDIR" | "ELOOP" => "BadResource",
			"EBUSY" => "Busy",
			_ => "Unknown",
		}
	}

	/// `${SystemError}` from `@effect/platform-node` `FileSystem.<method>`.
	pub fn effect_system_error(&self, method: &str, path: &str) -> String {
		format!("SystemError: {}: FileSystem.{method} ({path}): {}", self.effect_reason(), self.message())
	}
}

impl std::fmt::Display for FsError {
	/// `${error}`
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Error: {}", self.message())
	}
}

fn errno_info(errno: i32) -> (&'static str, &'static str) {
	match errno {
		libc::ENOENT => ("ENOENT", "no such file or directory"),
		libc::EACCES => ("EACCES", "permission denied"),
		libc::EPERM => ("EPERM", "operation not permitted"),
		libc::EEXIST => ("EEXIST", "file already exists"),
		libc::EISDIR => ("EISDIR", "illegal operation on a directory"),
		libc::ENOTDIR => ("ENOTDIR", "not a directory"),
		libc::ELOOP => ("ELOOP", "too many symbolic links encountered"),
		libc::EBUSY => ("EBUSY", "resource busy or locked"),
		libc::ENOSPC => ("ENOSPC", "no space left on device"),
		libc::EROFS => ("EROFS", "read-only file system"),
		libc::EMFILE => ("EMFILE", "too many open files"),
		libc::ENAMETOOLONG => ("ENAMETOOLONG", "name too long"),
		_ => ("UNKNOWN", "unknown error"),
	}
}

fn fs_error(error: &std::io::Error, syscall: &'static str, path: Option<&str>) -> FsError {
	let errno = error.raw_os_error().unwrap_or(0);
	let (code, description) = errno_info(errno);
	FsError {
		errno: -errno,
		code: code.to_string(),
		syscall,
		path: path.map(str::to_string),
		description: description.to_string(),
	}
}

/// `fs.readFile(path)`: `open` errors carry the path, `read` errors do not.
pub fn read_file(path: &str) -> Result<Vec<u8>, FsError> {
	use std::io::Read;
	let mut file = std::fs::File::open(path).map_err(|e| fs_error(&e, "open", Some(path)))?;
	let mut buf = Vec::new();
	file.read_to_end(&mut buf).map_err(|e| fs_error(&e, "read", None))?;
	Ok(buf)
}

/// `fs.writeFile(path, content)`
pub fn write_file(path: &str, content: &[u8]) -> Result<(), FsError> {
	use std::io::Write;
	let mut file = std::fs::File::create(path).map_err(|e| fs_error(&e, "open", Some(path)))?;
	file.write_all(content).map_err(|e| fs_error(&e, "write", None))
}

/// `fs.existsSync(path)`
pub fn exists(path: &str) -> bool {
	!path.is_empty() && std::fs::metadata(path).is_ok()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fs_errors_match_node() {
		let error = read_file("./definitely-missing.json").unwrap_err();
		assert_eq!(error.to_string(), "Error: ENOENT: no such file or directory, open './definitely-missing.json'");
		assert_eq!(
			crate::js::json::stringify(&error.to_json()),
			r#"{"errno":-2,"code":"ENOENT","syscall":"open","path":"./definitely-missing.json"}"#
		);
		assert_eq!(
			error.effect_system_error("readFile", "x.jsonc").replace("definitely-missing.json", "x.jsonc"),
			"SystemError: NotFound: FileSystem.readFile (x.jsonc): ENOENT: no such file or directory, open './x.jsonc'"
		);
		let error = read_file("/").unwrap_err();
		assert_eq!(error.to_string(), "Error: EISDIR: illegal operation on a directory, read");
	}

	#[test]
	fn resolve_normalises() {
		assert_eq!(path_resolve("/a/b/../c/./d"), PathBuf::from("/a/c/d"));
		assert_eq!(path_join("/home/me", "/.dotenvx/x.keys"), PathBuf::from("/home/me/.dotenvx/x.keys"));
		assert!(path_resolve("logs").is_absolute());
	}

	#[test]
	fn color_depth_rules() {
		let env = |pairs: &'static [(&'static str, &'static str)]| {
			move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string())
		};
		assert_eq!(color_depth_from(&env(&[])), 1);
		assert_eq!(color_depth_from(&env(&[("TERM", "xterm-256color")])), 8);
		assert_eq!(color_depth_from(&env(&[("TERM", "xterm-256color"), ("NO_COLOR", "")])), 1);
		assert_eq!(color_depth_from(&env(&[("COLORTERM", "truecolor")])), 24);
		assert_eq!(color_depth_from(&env(&[("FORCE_COLOR", "0")])), 1);
	}
}
