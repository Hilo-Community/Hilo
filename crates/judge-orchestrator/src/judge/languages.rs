//! Checks for code outside the Node.js toolchain, as data: which files a check covers, which
//! program runs it (found on the Host, never chosen by a model), its arguments, how it reports.
//!
//! * The built-in table uses the compilers and interpreters the user already has installed.
//!   They only read the code: nothing of the repository runs (`AGENTS.md` rule 6), so they
//!   apply to untrusted workspaces too.
//! * A trusted workspace may add or replace checks in `.hilo/checks.json` (its own build or
//!   test commands): repository-configured programs, refused while it is untrusted.
//! * Every command runs in the task worktree's sandbox, like the Node.js checks (rules 1, 5).
//!
//! A check is a `Build` (the compiler type-checks the file: passing can make it `🟢`) or a
//! `Syntax` check (it can only find errors: passing leaves the file `🟡`). A language Hilo
//! knows but nothing here could check keeps the change `🟡`, with the reason.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use host_core::{GatedCapability, WorkspaceTrustGate};
use serde::Deserialize;

use super::diagnostics::ColumnUnit;
use super::pipeline::ToolCommand;

/// Where a trusted workspace declares its own checks.
pub const WORKSPACE_CHECKS: &str = ".hilo/checks.json";
/// Placeholder for one changed file: the check runs once per file.
const FILE: &str = "{file}";
/// Placeholder for every changed file it covers, in one run.
const FILES: &str = "{files}";
/// At most this many runs of a per-file check in one verification.
pub const MAX_RUNS_PER_CHECK: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckStrength {
    /// Parses only: finds broken code, proves nothing about the rest.
    Syntax,
    /// Compiles or type-checks: a clean run counts towards `🟢`.
    Build,
}

/// One check, as data.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LanguageCheck {
    pub language: String,
    /// Lower-case, with the dot: `.cpp`.
    pub extensions: Vec<String>,
    /// Program names looked up on the Host's `PATH`, first found wins. Names only, no path.
    pub programs: Vec<String>,
    /// With `{file}` the check runs once per changed file, with `{files}` once for all of them;
    /// with neither, once for the whole workspace.
    pub args: Vec<String>,
    pub strength: CheckStrength,
    #[serde(default)]
    pub columns: ColumnUnit,
    /// Files at the workspace root that turn this check off: a project whose build defines
    /// include paths or modules a file checked alone would wrongly fail on.
    #[serde(default)]
    pub unless: Vec<String>,
    /// What to install when no program is found.
    #[serde(default)]
    pub install_hint: String,
}

impl LanguageCheck {
    #[must_use]
    pub fn covers(&self, path: &str) -> bool {
        has_extension(path, &self.extensions)
    }

    #[must_use]
    pub fn per_file(&self) -> bool {
        self.args.iter().any(|arg| arg == FILE)
    }

    /// The arguments of one run over `files`.
    #[must_use]
    pub fn arguments(&self, files: &[&str]) -> Vec<OsString> {
        let mut args = Vec::new();
        for arg in &self.args {
            match arg.as_str() {
                FILE | FILES => args.extend(files.iter().map(OsString::from)),
                other => args.push(OsString::from(other)),
            }
        }
        args
    }

    /// Runs over the workspace rather than over files.
    #[must_use]
    pub fn whole_workspace(&self) -> bool {
        !self.args.iter().any(|arg| arg == FILE || arg == FILES)
    }
}

/// A check with the program that will run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageCommand {
    pub check: LanguageCheck,
    pub tool: ToolCommand,
}

/// Code in a language nothing could check here, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncheckedLanguage {
    pub language: String,
    pub extensions: Vec<String>,
    pub reason: String,
}

impl UncheckedLanguage {
    #[must_use]
    pub fn covers(&self, path: &str) -> bool {
        has_extension(path, &self.extensions)
    }
}

/// What the language checks of one workspace are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanguagePlan {
    pub commands: Vec<LanguageCommand>,
    pub unchecked: Vec<UncheckedLanguage>,
    /// Toolchain directories the commands read (never write).
    pub read_only_paths: Vec<PathBuf>,
    /// The workspace's `.hilo/checks.json` could not be used.
    pub config_error: Option<String>,
}

/// Python, checked without running it: `compile()` of every file, errors as `path:line:col:`.
const PYTHON_SYNTAX: &str = r#"import sys
bad = 0
for path in sys.argv[1:]:
    try:
        with open(path, encoding='utf-8') as source:
            compile(source.read(), path, 'exec', dont_inherit=True)
    except SyntaxError as error:
        bad = 1
        print('%s:%d:%d: error: %s: %s' % (path, error.lineno or 1, error.offset or 1, type(error).__name__, error.msg))
    except (UnicodeDecodeError, ValueError) as error:
        bad = 1
        print('%s:1:1: error: %s' % (path, error))
sys.exit(bad)
"#;

/// Build systems that give C and C++ files include paths and flags a lone compile lacks.
const C_BUILD_FILES: &[&str] = &[
    "CMakeLists.txt",
    "Makefile",
    "makefile",
    "GNUmakefile",
    "meson.build",
    "BUILD",
    "BUILD.bazel",
    "WORKSPACE",
    "MODULE.bazel",
    "SConstruct",
    "configure.ac",
    "xmake.lua",
    "premake5.lua",
    "conanfile.txt",
    "conanfile.py",
    "vcpkg.json",
];

fn check(
    language: &str,
    extensions: &[&str],
    programs: &[&str],
    args: &[&str],
    strength: CheckStrength,
) -> LanguageCheck {
    LanguageCheck {
        language: language.into(),
        extensions: extensions.iter().map(|e| (*e).into()).collect(),
        programs: programs.iter().map(|p| (*p).into()).collect(),
        args: args.iter().map(|a| (*a).into()).collect(),
        strength,
        columns: ColumnUnit::Utf8Bytes,
        unless: Vec::new(),
        install_hint: String::new(),
    }
}

/// The checks Hilo knows, in order of preference.
#[must_use]
pub fn builtin_checks() -> Vec<LanguageCheck> {
    let mac = cfg!(target_os = "macos");
    let c_hint = if mac {
        "Install the Xcode Command Line Tools: xcode-select --install"
    } else {
        "Install a C/C++ compiler (clang or gcc)."
    };
    vec![
        LanguageCheck {
            unless: C_BUILD_FILES.iter().map(|f| (*f).into()).collect(),
            install_hint: c_hint.into(),
            ..check(
                "C++",
                &[".cpp", ".cc", ".cxx", ".c++", ".hpp", ".hh", ".hxx"],
                &["clang++", "g++", "c++"],
                &["-std=c++20", "-fsyntax-only", "-Wall", FILES],
                CheckStrength::Build,
            )
        },
        LanguageCheck {
            unless: C_BUILD_FILES.iter().map(|f| (*f).into()).collect(),
            install_hint: c_hint.into(),
            ..check(
                "C",
                &[".c"],
                &["clang", "gcc", "cc"],
                &["-fsyntax-only", "-Wall", FILES],
                CheckStrength::Build,
            )
        },
        LanguageCheck {
            columns: ColumnUnit::Chars,
            install_hint: "Install Python 3 (python.org or your package manager).".into(),
            ..check(
                "Python",
                &[".py", ".pyi", ".pyw"],
                &["python3", "python"],
                &["-I", "-B", "-c", PYTHON_SYNTAX, FILES],
                CheckStrength::Syntax,
            )
        },
        LanguageCheck {
            install_hint: "Install Go (go.dev/dl).".into(),
            ..check(
                "Go",
                &[".go"],
                &["gofmt"],
                &["-e", "-l", FILES],
                CheckStrength::Syntax,
            )
        },
        LanguageCheck {
            install_hint: "Install Ruby.".into(),
            ..check(
                "Ruby",
                &[".rb", ".rake"],
                &["ruby"],
                &["-c", FILE],
                CheckStrength::Syntax,
            )
        },
        LanguageCheck {
            install_hint: "Install PHP.".into(),
            ..check(
                "PHP",
                &[".php"],
                &["php"],
                &["-d", "display_errors=1", "-d", "log_errors=0", "-l", FILE],
                CheckStrength::Syntax,
            )
        },
        check(
            "Shell",
            &[".sh", ".bash"],
            &["bash"],
            &["-n", FILE],
            CheckStrength::Syntax,
        ),
        check(
            "Zsh",
            &[".zsh"],
            &["zsh"],
            &["-n", FILE],
            CheckStrength::Syntax,
        ),
        LanguageCheck {
            install_hint: if mac {
                "Install Xcode or the Swift toolchain (swift.org)."
            } else {
                "Install the Swift toolchain (swift.org)."
            }
            .into(),
            ..check(
                "Swift",
                &[".swift"],
                &["swiftc"],
                &["-parse", FILES],
                CheckStrength::Syntax,
            )
        },
        LanguageCheck {
            install_hint: "Install Lua.".into(),
            ..check(
                "Lua",
                &[".lua"],
                &["luac", "luac5.4", "luac5.3"],
                &["-p", FILES],
                CheckStrength::Syntax,
            )
        },
    ]
}

/// Languages Hilo recognises but has no built-in check for yet: a change to them stays `🟡`
/// unless the workspace declares a check in `.hilo/checks.json`.
const KNOWN_UNCHECKED: &[(&str, &[&str])] = &[
    ("Rust", &[".rs"]),
    ("Java", &[".java"]),
    ("Kotlin", &[".kt", ".kts"]),
    ("Scala", &[".scala", ".sc"]),
    ("C#", &[".cs"]),
    ("F#", &[".fs", ".fsx"]),
    ("Visual Basic", &[".vb"]),
    ("Dart", &[".dart"]),
    ("Elixir", &[".ex", ".exs"]),
    ("Erlang", &[".erl"]),
    ("Haskell", &[".hs"]),
    ("OCaml", &[".ml", ".mli"]),
    ("Clojure", &[".clj", ".cljs", ".cljc"]),
    ("Zig", &[".zig"]),
    ("Nim", &[".nim"]),
    ("Julia", &[".jl"]),
    ("R", &[".r"]),
    ("Perl", &[".pl", ".pm"]),
    ("Groovy", &[".groovy"]),
    ("Objective-C", &[".m", ".mm"]),
    ("Fortran", &[".f90", ".f95", ".f03"]),
    ("Solidity", &[".sol"]),
];

/// Code the Node.js toolchain covers: without its tools, it stays `🟡`.
pub const NODE_EXTENSIONS: &[&str] = &[
    ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".vue", ".svelte",
];

/// The language checks for `gate`'s workspace: the built-in table, overridden by the
/// workspace's own checks when it is trusted.
#[must_use]
pub fn language_plan(gate: &WorkspaceTrustGate) -> LanguagePlan {
    let root = gate.workspace_root();
    let mut plan = LanguagePlan::default();
    let mut checks = builtin_checks();
    let path = Path::new(WORKSPACE_CHECKS);
    if root.join(path).is_file() {
        match gate.authorize(GatedCapability::WorkspaceLocalBinary) {
            Ok(()) => match workspace_checks(&root.join(path)) {
                Ok(own) => {
                    // The workspace's checks replace the built-in ones for their files.
                    checks.retain(|builtin| {
                        !builtin
                            .extensions
                            .iter()
                            .any(|ext| own.iter().any(|check| check.extensions.contains(ext)))
                    });
                    let mut own = own;
                    own.append(&mut checks);
                    checks = own;
                }
                Err(error) => plan.config_error = Some(format!("{WORKSPACE_CHECKS}: {error}")),
            },
            Err(_) => {
                plan.config_error = Some(format!(
                    "{WORKSPACE_CHECKS} is ignored until you trust this workspace."
                ));
            }
        }
    }
    for check in checks {
        if let Some(marker) = check.unless.iter().find(|file| root.join(file).exists()) {
            plan.unchecked.push(UncheckedLanguage {
                language: check.language.clone(),
                extensions: check.extensions.clone(),
                reason: format!(
                    "{} files of a project built by {marker} are not checked yet: declare its \
                     build in {WORKSPACE_CHECKS}.",
                    check.language
                ),
            });
            continue;
        }
        match check.programs.iter().find_map(|name| find_program(name)) {
            Some(found) => {
                plan.read_only_paths.extend(found.read_only.iter().cloned());
                plan.commands.push(LanguageCommand {
                    tool: ToolCommand {
                        program: found.program.clone(),
                        leading_args: Vec::new(),
                        env: found.env.clone(),
                    },
                    check,
                });
            }
            None => plan.unchecked.push(UncheckedLanguage {
                reason: format!(
                    "No {} checker was found ({}). {}",
                    check.language,
                    check.programs.join(", "),
                    check.install_hint
                )
                .trim_end()
                .to_string(),
                language: check.language,
                extensions: check.extensions,
            }),
        }
    }
    for (language, extensions) in KNOWN_UNCHECKED {
        let covered = |ext: &&str| {
            plan.commands.iter().any(|c| c.check.covers(ext))
                || plan.unchecked.iter().any(|u| u.covers(ext))
        };
        if extensions.iter().any(covered) {
            continue;
        }
        plan.unchecked.push(UncheckedLanguage {
            language: (*language).into(),
            extensions: extensions.iter().map(|e| (*e).into()).collect(),
            reason: format!("Hilo has no {language} check yet: declare one in {WORKSPACE_CHECKS}."),
        });
    }
    plan.read_only_paths.sort();
    plan.read_only_paths.dedup();
    plan
}

fn workspace_checks(path: &Path) -> Result<Vec<LanguageCheck>, String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let checks: Vec<LanguageCheck> =
        serde_json::from_str(&text).map_err(|error| error.to_string())?;
    for check in &checks {
        if check.programs.is_empty()
            || check
                .programs
                .iter()
                .any(|name| name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.'))
        {
            return Err(format!(
                "{}: `programs` must be program names found on PATH, not paths",
                check.language
            ));
        }
        if check.extensions.is_empty() || check.extensions.iter().any(|ext| !ext.starts_with('.')) {
            return Err(format!(
                "{}: `extensions` must be like \".rs\"",
                check.language
            ));
        }
    }
    Ok(checks
        .into_iter()
        .map(|mut check| {
            for ext in &mut check.extensions {
                *ext = ext.to_ascii_lowercase();
            }
            check
        })
        .collect())
}

fn has_extension(path: &str, extensions: &[String]) -> bool {
    let lower = path.to_ascii_lowercase();
    extensions.iter().any(|ext| lower.ends_with(ext.as_str()))
}

/// A program found on the Host, with what the sandbox must let it read and its environment.
#[derive(Debug, Clone)]
struct FoundProgram {
    program: PathBuf,
    read_only: Vec<PathBuf>,
    env: Vec<(OsString, OsString)>,
}

/// Directories searched, after `PATH`: a desktop app started from the Dock gets a short one.
const EXTRA_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

fn find_program(name: &str) -> Option<FoundProgram> {
    static FOUND: OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<String, Option<FoundProgram>>>,
    > = OnceLock::new();
    let cache = FOUND.get_or_init(Default::default);
    if let Some(found) = cache.lock().ok()?.get(name) {
        return found.clone();
    }
    let found = locate_program(name);
    if let Ok(mut cache) = cache.lock() {
        cache.insert(name.to_string(), found.clone());
    }
    found
}

fn locate_program(name: &str) -> Option<FoundProgram> {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    dirs.extend(EXTRA_DIRS.iter().map(PathBuf::from));
    let candidate = dirs
        .into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&file))
        .find(|candidate| candidate.is_file())?;
    if cfg!(target_os = "macos") && candidate.starts_with("/usr/bin") {
        if let Some(found) = xcode_tool(name) {
            return Some(found);
        }
        if XCRUN_SHIMS.contains(&name) {
            // A stub that would only offer to install the developer tools.
            return None;
        }
    }
    let (program, read_only) = resolve_program(&candidate)?;
    Some(FoundProgram {
        program,
        read_only,
        env: Vec::new(),
    })
}

/// The absolute path a program is run by, and the installations it needs to read.
///
/// Only the directory is resolved: the name stays the one it is called by, because some
/// drivers choose their mode from it (`swiftc` → `swift-driver`, `clang++` → `clang`). The
/// installation of the file the link points to is shared too, as the program runs from there.
fn resolve_program(candidate: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let target = candidate.canonicalize().ok()?;
    let program = match (candidate.parent(), candidate.file_name()) {
        (Some(dir), Some(name)) => dir.canonicalize().ok()?.join(name),
        _ => target.clone(),
    };
    let mut read_only: Vec<PathBuf> = Vec::new();
    for share in [toolchain_share(&program), toolchain_share(&target)]
        .into_iter()
        .flatten()
    {
        if !read_only.contains(&share) {
            read_only.push(share);
        }
    }
    Some((program, read_only))
}

/// `/usr/bin` programs that only forward to the selected Xcode or Command Line Tools.
const XCRUN_SHIMS: &[&str] = &[
    "clang", "clang++", "cc", "c++", "gcc", "g++", "python3", "swiftc", "swift",
];

/// The real program behind an `xcrun` stub, with the SDK its headers come from.
fn xcode_tool(name: &str) -> Option<FoundProgram> {
    if !XCRUN_SHIMS.contains(&name) {
        return None;
    }
    let run = |args: &[&str]| -> Option<PathBuf> {
        let output = Command::new("/usr/bin/xcrun").args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        let path = PathBuf::from(text.trim());
        path.is_absolute().then_some(path)
    };
    let (program, mut read_only) = resolve_program(&run(&["--find", name])?)?;
    let mut env = Vec::new();
    if let Some(sdk) = run(&["--show-sdk-path"]) {
        read_only.extend(toolchain_share(&sdk));
        if read_only.iter().all(|dir| !sdk.starts_with(dir)) {
            read_only.push(sdk.clone());
        }
        env.push((OsString::from("SDKROOT"), sdk.into_os_string()));
    }
    Some(FoundProgram {
        program,
        read_only,
        env,
    })
}

/// The installation a program belongs to (`<prefix>/bin/tool` → `<prefix>`), shared read-only
/// unless the sandbox already reads it. Never `/` or the user's home itself.
fn toolchain_share(program: &Path) -> Option<PathBuf> {
    const READABLE: &[&str] = &[
        "/usr",
        "/bin",
        "/sbin",
        "/opt",
        "/System",
        "/Library",
        "/Applications/Xcode.app/Contents",
    ];
    if READABLE.iter().any(|root| program.starts_with(root)) {
        return None;
    }
    // A program inside an app bundle (another Xcode, `Xcode_26.6.app`): the whole signed bundle,
    // as the sandbox reads `Xcode.app`, because a driver such as `swiftc` loads more of it.
    if let Some(contents) = program.ancestors().find(|dir| {
        dir.file_name().is_some_and(|n| n == "Contents")
            && dir
                .parent()
                .and_then(Path::extension)
                .is_some_and(|ext| ext == "app")
    }) {
        return Some(contents.to_path_buf());
    }
    let dir = program.parent()?;
    let share = match dir.parent() {
        Some(prefix) if dir.file_name().is_some_and(|n| n == "bin") => prefix,
        _ => dir,
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let too_wide =
        share.parent().is_none() || home.as_deref().is_some_and(|home| home.starts_with(share));
    Some(if too_wide {
        dir.to_path_buf()
    } else {
        share.to_path_buf()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(root: &Path, store: &Path) -> WorkspaceTrustGate {
        WorkspaceTrustGate::open(store.join("trust.json"), root).unwrap()
    }

    #[test]
    fn arguments_expand_one_file_or_all_of_them() {
        let builtin = builtin_checks();
        let cpp = builtin.iter().find(|c| c.language == "C++").unwrap();
        assert!(cpp.covers("src/Main.CPP") && !cpp.covers("main.c"));
        assert!(!cpp.per_file() && !cpp.whole_workspace());
        assert_eq!(
            cpp.arguments(&["a.cpp", "b.cpp"]),
            ["-std=c++20", "-fsyntax-only", "-Wall", "a.cpp", "b.cpp"].map(OsString::from)
        );
        let ruby = builtin.iter().find(|c| c.language == "Ruby").unwrap();
        assert!(ruby.per_file());
    }

    #[test]
    fn a_c_project_with_its_own_build_is_not_compiled_file_by_file() {
        let workspace = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("CMakeLists.txt"), "").unwrap();
        let plan = language_plan(&gate(workspace.path(), store.path()));
        assert!(plan.commands.iter().all(|c| !c.check.covers("a.cpp")));
        let cpp = plan.unchecked.iter().find(|u| u.covers("a.cpp")).unwrap();
        assert!(cpp.reason.contains("CMakeLists.txt"));
        // Rust has no built-in check: known, so a Rust change is never silently `🟢`.
        assert!(plan.unchecked.iter().any(|u| u.covers("src/lib.rs")));
        assert!(!plan.unchecked.iter().any(|u| u.covers("README.md")));
    }

    #[test]
    fn workspace_checks_need_trust_and_replace_the_builtin_ones() {
        let workspace = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join(".hilo")).unwrap();
        std::fs::write(
            workspace.path().join(WORKSPACE_CHECKS),
            r#"[{"language":"Python","extensions":[".PY"],"programs":["definitely-not-a-hilo-tool"],"args":["{files}"],"strength":"build"}]"#,
        )
        .unwrap();
        let gate = gate(workspace.path(), store.path());
        let plan = language_plan(&gate);
        assert!(plan.config_error.unwrap().contains("trust"));

        gate.grant().unwrap();
        let plan = language_plan(&gate);
        assert_eq!(plan.config_error, None);
        // The workspace's own Python check replaced the built-in one; its program is missing.
        let python = plan.unchecked.iter().find(|u| u.covers("a.py")).unwrap();
        assert!(python.reason.contains("definitely-not-a-hilo-tool"));
        assert!(plan.commands.iter().all(|c| !c.check.covers("a.py")));

        std::fs::write(
            workspace.path().join(WORKSPACE_CHECKS),
            r#"[{"language":"X","extensions":[".x"],"programs":["/bin/sh"],"args":[],"strength":"build"}]"#,
        )
        .unwrap();
        assert!(language_plan(&gate)
            .config_error
            .unwrap()
            .contains("not paths"));
    }

    #[test]
    fn a_toolchain_is_shared_from_its_prefix_never_the_home_or_the_root() {
        assert_eq!(toolchain_share(Path::new("/usr/bin/clang")), None);
        assert_eq!(
            toolchain_share(Path::new("/nix/store/abc-gcc/bin/g++")),
            Some(PathBuf::from("/nix/store/abc-gcc"))
        );
        assert_eq!(
            toolchain_share(Path::new(
                "/Applications/Xcode_26.6.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin/swiftc"
            )),
            Some(PathBuf::from("/Applications/Xcode_26.6.app/Contents"))
        );
        assert_eq!(
            toolchain_share(Path::new("/tools/g++")),
            Some(PathBuf::from("/tools"))
        );
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            assert_eq!(
                toolchain_share(&home.join("bin/tool")),
                Some(home.join("bin"))
            );
        }
    }

    /// `swiftc` is a link to `swift-driver`, which reads its mode from the name it is run by.
    #[cfg(unix)]
    #[test]
    fn a_linked_driver_keeps_the_name_it_is_called_by() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let toolchain = root.join("swift/usr/bin");
        let shims = root.join("shims");
        std::fs::create_dir_all(&toolchain).unwrap();
        std::fs::create_dir_all(&shims).unwrap();
        std::fs::write(toolchain.join("swift-driver"), "").unwrap();
        std::os::unix::fs::symlink(toolchain.join("swift-driver"), toolchain.join("swiftc"))
            .unwrap();
        std::os::unix::fs::symlink(toolchain.join("swiftc"), shims.join("swiftc")).unwrap();

        let (program, read_only) = resolve_program(&shims.join("swiftc")).unwrap();
        assert_eq!(program, shims.join("swiftc"));
        assert!(read_only.contains(&root.join("swift/usr")), "{read_only:?}");
        assert!(read_only.contains(&shims), "{read_only:?}");
    }
}
