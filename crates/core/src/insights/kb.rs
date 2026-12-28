//! Knowledge base: where disk space hides on a Windows + WSL developer
//! machine, what each location is, and how to clean it properly.

use super::{Category, Clean, Safety};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Windows,
    Linux,
}

pub enum Marker {
    None,
    Sibling(&'static [&'static str]),
    SiblingExt(&'static [&'static str]),
    Child(&'static [&'static str]),
    SiblingOrChild(&'static [&'static str], &'static [&'static str]),
    /// A sibling from the first list and a child from the second.
    SiblingAndChild(&'static [&'static str], &'static [&'static str]),
    /// A parent named from the first list, next to a sibling from the second.
    ParentWithSibling(&'static [&'static str], &'static [&'static str]),
    Parent(&'static [&'static str]),
}

pub struct Group {
    pub id: &'static str,
    pub title: &'static str,
    pub cat: Category,
    pub safety: Safety,
    pub what: &'static str,
    pub how: &'static str,
    pub cmd: Option<&'static str>,
    /// Where `cmd` runs: "powershell" (Windows only), "wsl" (inside a distro)
    /// or "any" (the same text works in both shells).
    pub shell: &'static str,
    pub admin: bool,
    pub link: Option<(&'static str, &'static str)>,
    pub project_based: bool,
}

impl Group {
    /// The group with its command running in `shell` (see `shell`).
    const fn runs_in(self, shell: &'static str) -> Group {
        Group { shell, ..self }
    }
}

pub struct LocRule {
    pub group: &'static str,
    pub path: &'static str,
    pub scope: Scope,
    /// Item label; `{star}` is what the first `*` component matched, `{name}` the folder's name.
    pub label: &'static str,
    pub safety: Safety,
    pub clean: Clean,
    /// Only offered for `Clean::Command`; on other rules it names the tool's own
    /// equivalent. `{name}` is the folder's name and `{path}` its full path, as
    /// arguments; `{envpath}` is the path as a variable's value (see `fill_cmd`).
    pub cmd: Option<&'static str>,
    pub admin: bool,
    pub what: &'static str,
    pub how: &'static str,
    /// Short name of the rule's own clean mode, set together with `alts`.
    pub mode: &'static str,
    /// Other ways to clean the location, offered next to the rule's own.
    pub alts: &'static [AltRule],
    /// Children that cleaning always leaves in place, whatever else is excluded.
    pub keep: &'static [&'static str],
    /// Globs for files directly inside: cleaning always leaves the newest match of each
    /// in place, the one a running program still writes.
    pub keep_newest: &'static [&'static str],
}

/// Another way to clean a location, e.g. deleting a whole store where the
/// rule's own mode only prunes it. Commands run in the rule's shell.
pub struct AltRule {
    /// Short name of the mode ("delete entire store").
    pub label: &'static str,
    /// What to expect when picking it.
    pub note: &'static str,
    pub clean: Clean,
    pub cmd: Option<&'static str>,
}

impl LocRule {
    /// The rule with other clean modes; `mode` names the rule's own.
    const fn modes(self, mode: &'static str, alts: &'static [AltRule]) -> LocRule {
        LocRule { mode, alts, ..self }
    }
    /// The rule with its own "What is this?" text instead of its group's.
    const fn about(self, what: &'static str, how: &'static str) -> LocRule {
        LocRule { what, how, ..self }
    }
    /// The rule leaving the newest file of each glob in place.
    const fn keeping_newest(self, keep_newest: &'static [&'static str]) -> LocRule {
        LocRule { keep_newest, ..self }
    }
}

pub struct NameRule {
    pub group: &'static str,
    pub names: &'static [&'static str],
    pub marker: Marker,
    pub safety: Safety,
    pub clean: Clean,
    /// Item label is the project (parent folder) and activity is measured on the project.
    pub project: bool,
    pub min_item: u64,
}

pub struct Named {
    pub name: &'static str,
    pub root_only: bool,
    pub title: &'static str,
    pub what: &'static str,
    pub how: &'static str,
    pub safety: Safety,
}

const fn g(id: &'static str, title: &'static str, cat: Category, safety: Safety, what: &'static str, how: &'static str, cmd: Option<&'static str>, project_based: bool) -> Group {
    Group { id, title, cat, safety, what, how, cmd, shell: "powershell", admin: false, link: None, project_based }
}

pub static GROUPS: &[Group] = &[
    g("node_modules", "JavaScript dependencies (node_modules)", Category::DevArtifacts, Safety::Rebuild,
      "Packages installed for a project by npm, pnpm, yarn or bun.",
      "Delete for projects you are not actively working on; `npm install` / `pnpm install` restores them. pnpm hard-links files from its store, so the real saving can be smaller than the folder size; Strata shows the freeable amount.",
      None, true),
    g("rust-target", "Rust build output (target/)", Category::DevArtifacts, Safety::Rebuild,
      "Compiled artifacts and incremental caches written by cargo. Debug builds with many dependencies easily reach several GB per project.",
      "`cargo clean` in the project, or delete the folder; the next build recompiles.",
      None, true),
    g("python-venv", "Python virtual environments", Category::DevArtifacts, Safety::Rebuild,
      "Per-project interpreters and site-packages (.venv, venv). CUDA builds of PyTorch alone add 3-5 GB per environment.",
      "Recreate with `uv sync` (or `python -m venv .venv` + `pip install -r requirements.txt`). Environments created by uv hard-link packages from the uv cache, so deleting them frees less than their size.",
      None, true),
    g("py-tool-caches", "Python tool caches", Category::DevArtifacts, Safety::Safe,
      "Bytecode (__pycache__) and caches of pytest, mypy, ruff, tox, hypothesis and Jupyter checkpoints.",
      "Regenerated automatically on the next run.",
      None, false),
    g("web-build", "Web framework build caches", Category::DevArtifacts, Safety::Safe,
      "Build output and caches of Next.js, Nuxt, SvelteKit, Turborepo, Parcel, Vite, Angular, Expo and Docusaurus.",
      "Regenerated by the next dev server start or build.",
      None, true),
    g("gradle-build", "Gradle & Android build outputs", Category::DevArtifacts, Safety::Rebuild,
      "Per-project build/ and .gradle/ folders, including Android and React Native native builds.",
      "`./gradlew clean` or delete; rebuilt on the next build.",
      None, true),
    g("dotnet-build", ".NET build outputs (bin/obj)", Category::DevArtifacts, Safety::Rebuild,
      "Compiler output next to .csproj/.fsproj files.",
      "`dotnet clean` or delete; rebuilt on the next build.",
      None, true),
    g("vs-cache", "Visual Studio solution caches (.vs)", Category::DevArtifacts, Safety::Safe,
      "IntelliSense databases (Browse.VC.db, ipch) and per-solution state. Grows to GBs for C++ solutions.",
      "Close Visual Studio, then delete; it is rebuilt when the solution is opened.",
      None, true),
    g("cmake-build", "CMake build directories", Category::DevArtifacts, Safety::Rebuild,
      "Out-of-source build trees (contain CMakeCache.txt).",
      "Delete; reconfigure and rebuild with CMake.",
      None, true),
    g("maven-target", "Maven build output (target/)", Category::DevArtifacts, Safety::Rebuild,
      "Compiled classes and packaged jars next to pom.xml.",
      "`mvn clean` or delete.",
      None, true),
    g("game-engine", "Game engine caches (Unity Library, Unreal DerivedDataCache/Intermediate)", Category::DevArtifacts, Safety::Rebuild,
      "Imported asset caches, Unreal's shared derived data caches and intermediate build files. Regenerated when the project is opened, which can take a while for large projects.",
      "Delete with the editor closed. For an engine built from source, run GenerateProjectFiles.bat again afterwards and rebuild the engine, which takes a long while.",
      None, true),
    g("game-engines", "Installed game engines (Unreal Engine)", Category::Games, Safety::Review,
      "Unreal Engine versions installed through the Epic Games Launcher. One takes 30-60 GB, more with optional content such as MetaHuman, target platforms and debug symbols.",
      "Remove versions no project uses in the Epic Games Launcher (Unreal Engine › Library); the Options of a version there drop optional content you do not need. Projects open in a newer version after a conversion.",
      None, false),
    g("misc-build", "Other build outputs", Category::DevArtifacts, Safety::Rebuild,
      "Build trees of Zig, Dart/Flutter, Swift, Elixir, Haskell, Terraform and similar tools.",
      "Delete; recreated by the next build or `init`.",
      None, true),
    g("coverage", "Test coverage reports", Category::DevArtifacts, Safety::Safe,
      "HTML/LCOV coverage output (coverage/, htmlcov/, .nyc_output/).",
      "Regenerated by the next test run.",
      None, true),
    g("ml-runs", "ML experiment logs", Category::AiModels, Safety::Review,
      "Local run folders of Weights & Biases, PyTorch Lightning, MLflow, TensorBoard and Hydra. May contain checkpoints.",
      "Keep runs you still compare against; synced W&B runs are also in the cloud.",
      None, true),
    g("js-caches", "JavaScript package manager caches", Category::PackageCaches, Safety::Safe,
      "Download caches and content stores of npm, pnpm, yarn, bun, deno and browser test runners.",
      "Safe to clear; packages are downloaded again when needed. For the pnpm store use `pnpm store prune`, which removes only packages no project references.",
      None, false),
    g("py-caches", "Python package caches", Category::PackageCaches, Safety::Safe,
      "Wheel and download caches of pip, uv, poetry, conda and pixi.",
      "Safe to clear. Existing environments keep working even when they hard-link into the uv/conda cache; the shared files survive until the last link is gone.",
      None, false),
    g("rust-caches", "Cargo registry & git caches", Category::PackageCaches, Safety::Safe,
      "Downloaded .crate archives and their extracted sources.",
      "Delete; cargo downloads and extracts again on demand.",
      None, false),
    g("jvm-caches", "Gradle, Maven & JVM native caches", Category::PackageCaches, Safety::Safe,
      "Dependency caches, old Gradle distributions and extracted native libraries (JavaCPP, Skiko).",
      "Delete while no build is running (`gradle --stop`); dependencies are downloaded again.",
      None, false),
    g("dotnet-caches", "NuGet caches", Category::PackageCaches, Safety::Safe,
      "Global packages folder and HTTP caches.",
      "`dotnet nuget locals all --clear`.",
      Some("dotnet nuget locals all --clear"), false).runs_in("any"),
    g("go-caches", "Go build & module caches", Category::PackageCaches, Safety::Safe,
      "Compiler build cache and downloaded modules.",
      "`go clean -cache` and `go clean -modcache`.",
      Some("go clean -cache; go clean -modcache"), false).runs_in("any"),
    g("android", "Android emulators & SDK images", Category::VirtualMachines, Safety::Review,
      "Emulator disk images (AVDs) and downloaded system images, several GB each.",
      "Delete AVDs you no longer use from Android Studio's Device Manager; unused system images from the SDK Manager.",
      None, false),
    g("electron-caches", "App caches (VS Code, Cursor, Discord, Slack, Notion…)", Category::AppCaches, Safety::Safe,
      "Chromium-based apps keep HTTP, code and GPU caches in their profile folders; editors also keep extension downloads and IntelliSense caches.",
      "Close the app first; caches are rebuilt on the next start.",
      None, false),
    g("editor-data", "Editor & AI agent data (VS Code, Cursor, Copilot)", Category::AppCaches, Safety::Review,
      "Per-workspace editor state, including Copilot and Cursor chat history, agent worktrees and state database backups.",
      "Delete workspace folders you no longer open; chat history for those workspaces goes with them. Remove agent worktrees from the repo with `git worktree prune` afterwards.",
      None, false),
    g("conda-envs", "Conda environments", Category::DevArtifacts, Safety::Review,
      "Named conda/mamba environments, each a full Python installation with its packages (CUDA builds add several GB).",
      "Remove environments you no longer use with `conda env remove -n <name>`; recreate from an environment.yml when needed.",
      None, false),
    g("old-app-versions", "Old app versions (Discord, Slack, Postman, GitHub Desktop…)", Category::AppCaches, Safety::Safe,
      "Apps that update themselves with Squirrel keep the previous version folder (app-x.y.z) next to the current one.",
      "Only the newest version is used. Delete the older app-* folders while the app is closed.",
      None, false),
    Group {
        id: "ml-toolkits",
        title: "CUDA toolkits & GPU SDKs",
        cat: Category::AiModels,
        safety: Safety::Review,
        what: "Full CUDA toolkit installations (compiler, libraries, samples), 3-5 GB per version.",
        how: "PyTorch, TensorFlow and JAX wheels ship their own CUDA runtime, so a system toolkit is only needed to compile CUDA code. Uninstall versions you don't build against: Settings › Apps on Windows, `apt-get purge` of the matching cuda-toolkit package inside WSL.",
        cmd: None,
        shell: "powershell",
        admin: false,
        link: Some(("Open installed apps", "ms-settings:appsfeatures")),
        project_based: false,
    },
    g("browser-caches", "Browser caches", Category::AppCaches, Safety::Safe,
      "HTTP, code, GPU and service worker caches of Chrome, Edge, Brave, Vivaldi, Opera and Firefox profiles.",
      "Close the browser first. Logins and history are not affected.",
      None, false),
    g("gpu-caches", "GPU shader caches", Category::AppCaches, Safety::Safe,
      "Compiled shaders from NVIDIA, AMD, Intel and DirectX.",
      "Rebuilt automatically; the first launch of a game may stutter briefly.",
      None, false),
    g("ml-caches", "ML compiler & temp caches", Category::AiModels, Safety::Safe,
      "Compiled GPU kernels (Triton, TorchInductor, vLLM), compiler caches (sccache), pre-commit hook environments, Gradio uploads and joblib memoization.",
      "Regenerated automatically; first runs afterwards are slower.",
      None, false),
    g("ml-downloads", "Downloaded model weights & datasets", Category::AiModels, Safety::Review,
      "Weights and datasets cached by torch.hub, Whisper, ModelScope, KaggleHub, Keras, EasyOCR, FiftyOne and similar libraries.",
      "Re-downloadable, but large; delete what you no longer use.",
      None, false),
    g("temp", "Temporary files", Category::System, Safety::Safe,
      "Leftovers of installers and apps in the Temp folders, including debug traces of WSLg's Remote Desktop client.",
      "Of the Temp folders themselves Strata only takes items older than 7 days; files in use cannot be deleted and are skipped.",
      None, false),
    g("windows-update", "Windows Update & upgrade leftovers", Category::System, Safety::Safe,
      "Downloaded update packages, Delivery Optimization cache and previous Windows installations.",
      "Windows.old can only be removed through Settings › System › Storage › Temporary files. Update downloads are safe to delete when no update is installing: Windows downloads again what it still needs. Cumulative updates that are already installed are listed on their own; an unpacked one that waits to be installed is kept.",
      None, false),
    g("crash-dumps", "Crash dumps & error reports", Category::System, Safety::Safe,
      "Kernel, app and service crash dumps, Windows Error Reporting files and WSL's dumps of crashed Linux programs.",
      "Only useful for debugging a specific crash.",
      None, false),
    g("driver-leftovers", "Driver installer leftovers", Category::System, Safety::Safe,
      "Extracted installer packages left by NVIDIA, AMD and Intel setup programs.",
      "Not used after installation.",
      None, false),
    g("windows-logs", "Windows logs", Category::System, Safety::Review,
      "Component-based servicing, Windows Update and setup logs.",
      "Usually small; large CBS logs indicate repeated servicing failures worth looking at.",
      None, false),
    g("win-pkg-caches", "Windows package manager caches", Category::PackageCaches, Safety::Safe,
      "Download caches of Scoop, Chocolatey and winget.",
      "`scoop cache rm *` and `scoop cleanup *` for Scoop; delete the others.",
      None, false),
    g("steam", "Steam caches", Category::AppCaches, Safety::Safe,
      "Shader caches and leftover downloads in Steam libraries.",
      "Safe while Steam is closed; shaders are rebuilt on the next launch.",
      None, false),
    g("vms", "Virtual machine disks", Category::VirtualMachines, Safety::Review,
      "Disks of VirtualBox, VMware and Hyper-V machines.",
      "Delete machines from their manager so configuration and snapshots go with them.",
      None, false),
    g("user-scratch", "Your scratch folders", Category::ColdData, Safety::Review,
      "Folders named tmp*, temp* or scratch* in your home folder.",
      "Check for anything worth keeping before deleting.",
      None, false),
    g("teams-office", "Teams & Office caches", Category::AppCaches, Safety::Safe,
      "Teams caches (new and classic) and Office file caches.",
      "Quit Teams first; it rebuilds the cache.",
      None, false),
    g("media-caches", "Media editor caches", Category::AppCaches, Safety::Safe,
      "Adobe media cache files and similar render caches.",
      "Rebuilt when projects are opened.",
      None, false),
    g("linux-system", "Linux system caches & logs", Category::Wsl, Safety::Safe,
      "apt package archives, systemd journal, crash reports, core dumps, trash and old temp files inside WSL.",
      "`apt-get clean` and `journalctl --vacuum-size=200M` run as root. Old /tmp entries skip sockets of running sessions (tmux, ssh-agent, systemd).",
      None, false),
    g("dev-installers", "Developer tool installer caches", Category::PackageCaches, Safety::Safe,
      "Installer payloads the Visual Studio Installer keeps after installing, only for later repairs and updates.",
      "The installer downloads payloads again when a repair or update needs them; its records of what is installed are kept. Deleting needs administrator rights. Run `vs_installer.exe --nocache` once (or set the KeepDownloadedPayloads policy to 0) so it stops keeping them.",
      None, false),
    g("docker-linux", "Docker Engine data", Category::Wsl, Safety::Review,
      "Images, containers, volumes and build cache of a Docker engine installed inside the distro (not Docker Desktop).",
      "`docker system df` shows what is reclaimable; `docker system prune -f` removes stopped containers, dangling images and unused networks.",
      Some("docker system df"), false).runs_in("wsl"),
];

const W: Scope = Scope::Windows;
const L: Scope = Scope::Linux;

const fn loc(group: &'static str, path: &'static str, scope: Scope, label: &'static str, safety: Safety, clean: Clean) -> LocRule {
    LocRule { group, path, scope, label, safety, clean, cmd: None, admin: false, what: "", how: "", mode: "", alts: &[], keep: &[], keep_newest: &[] }
}

const fn locc(group: &'static str, path: &'static str, scope: Scope, label: &'static str, safety: Safety, clean: Clean, cmd: &'static str, admin: bool) -> LocRule {
    LocRule { group, path, scope, label, safety, clean, cmd: Some(cmd), admin, what: "", how: "", mode: "", alts: &[], keep: &[], keep_newest: &[] }
}

const fn info(path: &'static str, scope: Scope, label: &'static str, what: &'static str, how: &'static str, safety: Safety) -> LocRule {
    LocRule { group: "", path, scope, label, safety, clean: Clean::None, cmd: None, admin: false, what, how, mode: "", alts: &[], keep: &[], keep_newest: &[] }
}

use Clean::{Command as Cmd, Contents, Delete, OlderThan};
use Safety::{Info, Rebuild, Review, Safe};

/// pnpm: deleting the whole store instead of pruning what no project references.
const PNPM_ALL: &[AltRule] = &[AltRule { label: "delete entire store", note: "projects download their packages again on the next install", clean: Delete, cmd: None }];
/// uv: pruning only what uv no longer uses instead of deleting the whole cache.
const UV_PRUNE: &[AltRule] =
    &[AltRule { label: "prune unused", note: "removes only entries uv no longer uses; the rest stays cached", clean: Cmd, cmd: Some("uv cache prune --cache-dir {path}") }];
/// pre-commit: removing environments of configs that no longer exist.
const PRE_COMMIT_GC_W: &[AltRule] = &[AltRule {
    label: "remove unused environments",
    note: "keeps the hook environments of configs that still exist",
    clean: Cmd,
    cmd: Some("$env:PRE_COMMIT_HOME = {envpath}; pre-commit gc; Remove-Item Env:PRE_COMMIT_HOME"),
}];
const PRE_COMMIT_GC_L: &[AltRule] = &[AltRule {
    label: "remove unused environments",
    note: "keeps the hook environments of configs that still exist",
    clean: Cmd,
    cmd: Some("PRE_COMMIT_HOME={envpath} pre-commit gc"),
}];
/// conda: cleaning this package folder, not whichever one the conda on PATH uses.
const CONDA_CLEAN_W: &str = "$env:CONDA_PKGS_DIRS = {envpath}; conda clean --all -y; Remove-Item Env:CONDA_PKGS_DIRS";
const CONDA_CLEAN_L: &str = "CONDA_PKGS_DIRS={envpath} conda clean --all -y";
/// apt: removing only package files that can no longer be downloaded.
const APT_AUTOCLEAN: &[AltRule] =
    &[AltRule { label: "only obsolete packages", note: "removes only package files that can no longer be downloaded", clean: Cmd, cmd: Some("apt-get autoclean") }];

/// Where Windows Update puts what it downloads, one folder per update.
pub const UPDATE_DOWNLOADS: &str = "{windir}\\SoftwareDistribution\\Download";

pub static LOCATIONS: &[LocRule] = &[
    // JavaScript
    locc("js-caches", "{local}\\npm-cache", W, "npm cache", Safe, Delete, "npm cache clean --force", false),
    locc("js-caches", "{roaming}\\npm-cache", W, "npm cache", Safe, Delete, "npm cache clean --force", false),
    locc("js-caches", "{home}\\npm-cache", W, "npm cache (custom location)", Safe, Delete, "npm cache clean --force", false),
    locc("js-caches", "{local}\\pnpm\\store", W, "pnpm store", Safe, Cmd, "pnpm store prune --store-dir {path}", false).modes("prune unused", PNPM_ALL),
    locc("js-caches", "{home}\\.pnpm-store", W, "pnpm store", Safe, Cmd, "pnpm store prune --store-dir {path}", false).modes("prune unused", PNPM_ALL),
    locc("js-caches", "{root}\\.pnpm-store", W, "pnpm store (drive root)", Safe, Cmd, "pnpm store prune --store-dir {path}", false).modes("prune unused", PNPM_ALL),
    locc("js-caches", "{local}\\pnpm-cache", W, "pnpm metadata cache", Safe, Delete, "pnpm cache delete", false),
    locc("js-caches", "{local}\\Yarn\\Cache", W, "yarn cache", Safe, Delete, "yarn cache clean", false),
    locc("js-caches", "{local}\\Yarn\\Berry\\cache", W, "yarn berry cache", Safe, Delete, "yarn cache clean --all", false),
    locc("js-caches", "{home}\\.bun\\install\\cache", W, "bun cache", Safe, Delete, "bun pm cache rm", false),
    locc("js-caches", "{local}\\deno", W, "deno cache", Safe, Delete, "deno clean", false),
    loc("js-caches", "{local}\\node-gyp\\Cache", W, "node-gyp headers", Safe, Delete),
    locc("js-caches", "{local}\\ms-playwright", W, "Playwright browsers", Review, Delete, "npx playwright uninstall --all", false),
    LocRule { group: "js-caches", path: "{local}\\ms-playwright-go", scope: W, label: "Playwright-Go driver", safety: Safe, clean: Delete, cmd: None, admin: false,
      what: "The Node.js runtime and Playwright package that playwright-go downloads to drive browsers; the browsers themselves are in ms-playwright.",
      how: "Programs that call playwright.Install() download it again; otherwise run `go run github.com/playwright-community/playwright-go/cmd/playwright@latest install`.", mode: "", alts: &[], keep: &[], keep_newest: &[] },
    loc("js-caches", "{home}\\.cache\\puppeteer", W, "Puppeteer browsers", Review, Delete),
    loc("js-caches", "{local}\\Cypress\\Cache", W, "Cypress binaries", Safe, Delete),
    loc("js-caches", "{local}\\electron\\Cache", W, "Electron downloads", Safe, Delete),
    loc("js-caches", "{local}\\electron-builder\\Cache", W, "electron-builder cache", Safe, Delete),
    loc("js-caches", "{local}\\Turborepo", W, "Turborepo cache", Safe, Delete),
    // Python
    locc("py-caches", "{local}\\pip\\cache", W, "pip cache", Safe, Delete, "pip cache purge", false),
    locc("py-caches", "{home}\\.cache\\pip", W, "pip cache", Safe, Delete, "pip cache purge", false),
    locc("py-caches", "{local}\\uv\\cache", W, "uv cache", Safe, Delete, "uv cache clean", false).modes("delete entire cache", UV_PRUNE),
    locc("py-caches", "{home}\\.cache\\uv", W, "uv cache", Safe, Delete, "uv cache clean", false).modes("delete entire cache", UV_PRUNE),
    locc("py-caches", "{local}\\pypoetry\\Cache\\cache", W, "poetry cache", Safe, Delete, "poetry cache clear --all -n pypi", false),
    loc("py-caches", "{local}\\pypoetry\\Cache\\artifacts", W, "poetry artifacts", Safe, Delete),
    loc("python-venv", "{local}\\pypoetry\\Cache\\virtualenvs\\*", W, "", Rebuild, Delete),
    loc("python-venv", "{home}\\.virtualenvs\\*", W, "", Rebuild, Delete),
    loc("python-venv", "{home}\\Envs\\*", W, "", Rebuild, Delete),
    locc("conda-envs", "{home}\\miniconda3\\envs\\*", W, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("conda-envs", "{home}\\anaconda3\\envs\\*", W, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("conda-envs", "{home}\\miniforge3\\envs\\*", W, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("conda-envs", "{home}\\.conda\\envs\\*", W, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("conda-envs", "{local}\\miniconda3\\envs\\*", W, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("py-caches", "{home}\\miniconda3\\pkgs", W, "conda packages", Safe, Cmd, CONDA_CLEAN_W, false),
    locc("py-caches", "{home}\\anaconda3\\pkgs", W, "conda packages", Safe, Cmd, CONDA_CLEAN_W, false),
    locc("py-caches", "{home}\\miniforge3\\pkgs", W, "conda packages", Safe, Cmd, CONDA_CLEAN_W, false),
    locc("py-caches", "{home}\\.conda\\pkgs", W, "conda packages", Safe, Cmd, CONDA_CLEAN_W, false),
    locc("py-caches", "{local}\\rattler\\cache", W, "pixi / rattler cache", Safe, Delete, "pixi clean cache", false),
    loc("py-caches", "{local}\\pipx\\pipx\\Cache", W, "pipx cache", Safe, Delete),
    loc("py-caches", "{home}\\local-pypi", W, "local PyPI mirror", Review, Delete),
    // Rust
    loc("rust-caches", "{home}\\.cargo\\registry\\src", W, "cargo extracted sources", Safe, Delete),
    loc("rust-caches", "{home}\\.cargo\\registry\\cache", W, "cargo .crate downloads", Safe, Delete),
    loc("rust-caches", "{home}\\.cargo\\git\\checkouts", W, "cargo git checkouts", Safe, Delete),
    loc("rust-caches", "{home}\\.cargo\\git\\db", W, "cargo git databases", Safe, Delete),
    // JVM
    loc("jvm-caches", "{home}\\.gradle\\caches", W, "Gradle caches", Safe, Delete),
    loc("jvm-caches", "{home}\\.gradle\\wrapper\\dists", W, "Gradle distributions", Safe, Delete),
    loc("jvm-caches", "{home}\\.gradle\\daemon", W, "Gradle daemon logs", Safe, Delete),
    loc("jvm-caches", "{home}\\.m2\\repository", W, "Maven repository", Review, Delete),
    loc("jvm-caches", "{home}\\.javacpp\\cache", W, "JavaCPP native libraries", Safe, Delete),
    loc("jvm-caches", "{home}\\.skiko", W, "Skiko native libraries", Safe, Delete),
    loc("jvm-caches", "{home}\\.konan", W, "Kotlin/Native toolchain", Review, Delete),
    // .NET, Go
    loc("dotnet-caches", "{home}\\.nuget\\packages", W, "NuGet packages", Safe, Delete),
    loc("dotnet-caches", "{local}\\NuGet\\v3-cache", W, "NuGet HTTP cache", Safe, Delete),
    loc("dotnet-caches", "{local}\\NuGet\\Cache", W, "NuGet cache", Safe, Delete),
    loc("dotnet-caches", "{local}\\NuGet\\plugins-cache", W, "NuGet plugin cache", Safe, Delete),
    locc("go-caches", "{local}\\go-build", W, "Go build cache", Safe, Delete, "go clean -cache", false),
    locc("go-caches", "{home}\\go\\pkg\\mod", W, "Go module cache", Rebuild, Cmd, "$env:GOMODCACHE = {envpath}; go clean -modcache; Remove-Item Env:GOMODCACHE", false),
    // Android
    loc("android", "{home}\\.android\\avd\\*.avd", W, "", Review, Delete),
    loc("android", "{local}\\Android\\Sdk\\system-images", W, "SDK system images", Review, Delete),
    loc("android", "{home}\\.android\\cache", W, "Android tool cache", Safe, Delete),
    loc("android", "{local}\\Google\\AndroidStudio*\\caches", W, "", Safe, Delete),
    // Electron / editors (wildcards over app folders)
    loc("electron-caches", "{roaming}\\*\\Cache", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\Code Cache", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\GPUCache", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\DawnCache", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\DawnGraphiteCache", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\CachedData", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\CachedExtensionVSIXs", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\CachedProfilesData", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\logs", W, "", Safe, Delete),
    loc("electron-caches", "{roaming}\\*\\Service Worker\\CacheStorage", W, "", Safe, Delete),
    loc("editor-data", "{roaming}\\*\\User\\workspaceStorage", W, "", Review, Delete),
    loc("editor-data", "{roaming}\\Cursor\\User\\globalStorage\\state.vscdb.backup", W, "Cursor state backup", Safe, Delete),
    loc("editor-data", "{home}\\.cursor\\worktrees\\*\\*", W, "", Review, Delete),
    loc("electron-caches", "{local}\\Microsoft\\VisualStudio\\*\\ComponentModelCache", W, "Visual Studio {star} › ComponentModelCache", Safe, Delete),
    loc("electron-caches", "{local}\\Microsoft\\vscode-cpptools", W, "C/C++ IntelliSense cache", Safe, Delete),
    // Browsers
    loc("browser-caches", "{local}\\Google\\Chrome\\User Data\\*\\Cache", W, "Chrome › {star} › HTTP cache", Safe, Delete),
    loc("browser-caches", "{local}\\Google\\Chrome\\User Data\\*\\Code Cache", W, "Chrome › {star} › Code cache", Safe, Delete),
    loc("browser-caches", "{local}\\Google\\Chrome\\User Data\\*\\GPUCache", W, "Chrome › {star} › GPU cache", Safe, Delete),
    loc("browser-caches", "{local}\\Google\\Chrome\\User Data\\*\\Service Worker\\CacheStorage", W, "Chrome › {star} › Service worker cache", Safe, Delete),
    loc("browser-caches", "{local}\\Google\\Chrome\\User Data\\optimization_guide_model_store", W, "Chrome › On-device models", Safe, Delete),
    LocRule { group: "browser-caches", path: "{local}\\Google\\Chrome\\User Data\\OptGuideOnDeviceModel", scope: W, label: "Chrome › Gemini Nano model", safety: Review, clean: Delete, cmd: None, admin: false,
      what: "The on-device AI model Chrome downloads for its built-in AI features (about 4 GB).",
      how: "Chrome downloads it again unless the GenAILocalFoundationalModelSettings policy is set to 1, or the on-device AI option is turned off in chrome://settings/system.", mode: "", alts: &[], keep: &[], keep_newest: &[] },
    loc("browser-caches", "{local}\\Microsoft\\Edge\\User Data\\*\\Cache", W, "Edge › {star} › HTTP cache", Safe, Delete),
    loc("browser-caches", "{local}\\Microsoft\\Edge\\User Data\\*\\Code Cache", W, "Edge › {star} › Code cache", Safe, Delete),
    loc("browser-caches", "{local}\\Microsoft\\Edge\\User Data\\*\\Service Worker\\CacheStorage", W, "Edge › {star} › Service worker cache", Safe, Delete),
    loc("browser-caches", "{local}\\BraveSoftware\\Brave-Browser\\User Data\\*\\Cache", W, "Brave › {star} › HTTP cache", Safe, Delete),
    loc("browser-caches", "{local}\\BraveSoftware\\Brave-Browser\\User Data\\*\\Code Cache", W, "Brave › {star} › Code cache", Safe, Delete),
    loc("browser-caches", "{local}\\BraveSoftware\\Brave-Browser\\User Data\\*\\Service Worker\\CacheStorage", W, "Brave › {star} › Service worker cache", Safe, Delete),
    loc("browser-caches", "{local}\\Vivaldi\\User Data\\*\\Cache", W, "Vivaldi › {star} › HTTP cache", Safe, Delete),
    // Opera keeps its profile in Roaming and its cache in Local; {star} is "Opera Stable" or "Opera GX Stable"
    loc("browser-caches", "{local}\\Opera Software\\*\\Cache", W, "{star} › HTTP cache", Safe, Delete),
    loc("browser-caches", "{roaming}\\Opera Software\\*\\Cache", W, "{star} › HTTP cache", Safe, Delete),
    loc("browser-caches", "{local}\\Mozilla\\Firefox\\Profiles\\*\\cache2", W, "Firefox › {star} › HTTP cache", Safe, Delete),

    // Unreal Engine: the derived data (cooked shaders, textures, meshes) every project shares
    loc("game-engine", "{local}\\UnrealEngine\\Common\\DerivedDataCache", W, "Unreal shared DerivedDataCache", Rebuild, Delete).about(
      "Unreal Engine's local derived data cache, shared by every project and engine version: compiled shaders and processed textures, meshes and animations. It is never trimmed and easily grows to tens of GB.",
      "Delete with every Unreal Editor closed. The next time a project opens, the editor compiles shaders and rebuilds the data it needs again, which can take a long while."),
    loc("game-engine", "{local}\\UnrealEngine\\Common\\Zen\\Data", W, "Unreal Zen cache", Rebuild, Delete).about(
      "The store of Unreal Engine's Zen server (UE 5.4 and later), which keeps the shared derived data cache instead of DerivedDataCache: compiled shaders and processed assets of every project.",
      "Close every Unreal Editor and end zenserver.exe in Task Manager first, then delete. The next time a project opens, the editor compiles shaders and rebuilds the data it needs again."),
    // an installed engine writes its intermediate files here, as its own folder is read-only
    loc("game-engine", "{local}\\UnrealEngine\\*.*\\Intermediate", W, "Unreal {star} intermediate files", Rebuild, Delete).about(
      "Intermediate files an installed Unreal Engine version writes outside its read-only install folder, such as generated shader and build files.",
      "Delete with every Unreal Editor closed; the engine writes what it needs again. The Saved folder next to it holds your editor settings and stays."),
    loc("game-engines", "{pf}\\Epic Games\\UE_*", W, "", Review, Clean::None),
    // GPU
    loc("gpu-caches", "{local}\\NVIDIA\\DXCache", W, "NVIDIA DirectX cache", Safe, Contents),
    loc("gpu-caches", "{local}\\NVIDIA\\GLCache", W, "NVIDIA OpenGL cache", Safe, Contents),
    loc("gpu-caches", "{local}\\NVIDIA Corporation\\NV_Cache", W, "NVIDIA compute cache", Safe, Contents),
    loc("gpu-caches", "{local}\\D3DSCache", W, "DirectX shader cache", Safe, Contents),
    loc("gpu-caches", "{local}\\AMD\\DxCache", W, "AMD DirectX cache", Safe, Contents),
    loc("gpu-caches", "{local}\\AMD\\DxcCache", W, "AMD DXC cache", Safe, Contents),
    loc("gpu-caches", "{local}\\AMD\\VkCache", W, "AMD Vulkan cache", Safe, Contents),
    loc("gpu-caches", "{local}\\Intel\\ShaderCache", W, "Intel shader cache", Safe, Contents),
    // ML
    loc("ml-caches", "{home}\\.triton\\cache", W, "Triton kernel cache", Safe, Delete),
    loc("ml-caches", "{temp}\\torchinductor_*", W, "", Safe, Delete),
    loc("ml-caches", "{temp}\\gradio", W, "Gradio temp files", Safe, Delete),
    loc("ml-caches", "{home}\\.gradio", W, "Gradio files", Safe, Delete),
    loc("ml-caches", "{home}\\cachedir_joblib", W, "joblib memo cache", Safe, Delete),
    loc("ml-caches", "{home}\\.cache\\torch\\kernels", W, "torch kernel cache", Safe, Delete),
    loc("ml-caches", "{home}\\.unsloth", W, "Unsloth cache", Safe, Delete),
    loc("ml-caches", "{home}\\.nv\\ComputeCache", W, "CUDA JIT cache", Safe, Delete),
    loc("ml-caches", "{roaming}\\NVIDIA\\ComputeCache", W, "CUDA JIT cache", Safe, Delete),
    loc("ml-caches", "{local}\\Mozilla\\sccache", W, "sccache compiler cache", Safe, Delete),
    loc("ml-caches", "{home}\\.cache\\torch_extensions", W, "torch C++ extension builds", Safe, Delete),
    locc("ml-caches", "{home}\\.cache\\pre-commit", W, "pre-commit environments", Safe, Delete, "pre-commit clean", false).modes("delete all environments", PRE_COMMIT_GC_W),
    loc("ml-toolkits", "{pf}\\NVIDIA GPU Computing Toolkit\\CUDA\\v*", W, "CUDA {name}", Review, Clean::None),
    loc("ml-downloads", "{home}\\.cache\\torch\\hub", W, "torch.hub weights", Review, Delete),
    loc("ml-downloads", "{home}\\.cache\\whisper", W, "Whisper models", Review, Delete),
    loc("ml-downloads", "{home}\\.cache\\modelscope", W, "ModelScope hub", Review, Delete),
    loc("ml-downloads", "{home}\\.modelscope", W, "ModelScope hub", Review, Delete),
    loc("ml-downloads", "{home}\\.cache\\kagglehub", W, "KaggleHub", Review, Delete),
    loc("ml-downloads", "{home}\\.keras", W, "Keras models & datasets", Review, Delete),
    loc("ml-downloads", "{home}\\.EasyOCR", W, "EasyOCR models", Review, Delete),
    loc("ml-downloads", "{home}\\.paddleocr", W, "PaddleOCR models", Review, Delete),
    loc("ml-downloads", "{home}\\.cvlface_cache", W, "CVLFace models", Review, Delete),
    loc("ml-downloads", "{home}\\.fiftyone", W, "FiftyOne database", Review, Delete),
    loc("ml-downloads", "{home}\\fiftyone", W, "FiftyOne zoo datasets", Review, Delete),
    loc("ml-downloads", "{home}\\.dspy_cache", W, "DSPy LM call cache", Review, Delete),
    loc("ml-downloads", "{home}\\.cache\\clip", W, "CLIP weights", Review, Delete),
    loc("ml-downloads", "{home}\\.insightface", W, "InsightFace models", Review, Delete),
    loc("ml-downloads", "{home}\\.cache\\huggingface\\xet", W, "Hugging Face Xet chunk cache", Safe, Delete),
    loc("ml-downloads", "{home}\\.cache\\huggingface\\datasets", W, "Hugging Face datasets (Arrow cache)", Review, Delete),
    // Temp & system
    loc("temp", "{temp}", W, "Temp (older than 7 days)", Safe, OlderThan(7)),
    locc("temp", "{windir}\\Temp", W, "Windows\\Temp (older than 7 days)", Safe, OlderThan(7), "", true),
    loc("temp", "{local}\\Microsoft\\Windows\\INetCache", W, "Internet cache", Safe, Contents),
    loc("temp", "{temp}\\WinGet", W, "winget downloads", Safe, Delete),
    loc("temp", "{temp}\\chocolatey", W, "Chocolatey downloads", Safe, Delete),
    // msrdc.exe, which WSLg starts with every WSL start, leaves a trace of about 10 MB each time
    loc("temp", "{temp}\\DiagOutputDir\\RdClientAutoTrace", W, "Remote Desktop client traces (WSLg)", Safe, Contents)
        .about(
            "Debug traces (.etl) of Microsoft's Remote Desktop client, which WSL runs in the background to show Linux GUI apps (WSLg); the Azure Virtual Desktop client writes them here too. Every start leaves a trace of about 10 MB behind, however short it was, so a PC where WSL starts and stops often collects many GB. They are mainly useful to Microsoft support.",
            "Safe to delete; Strata leaves the newest trace, which a running client still writes. Hundreds from a few days mean that something, such as a scheduled task, keeps starting WSL. To stop the traces, set `WSLG_USE_MSTSC=true` under [system-distro-env] in %UserProfile%\\.wslgconfig (WSLg then uses the Remote Desktop client of Windows), or `guiApplications=false` under [wsl2] in %UserProfile%\\.wslconfig if you use no Linux GUI apps, then run `wsl --shutdown`.",
        )
        .keeping_newest(&["RdClientAutoTrace-*.etl", "MSRDCEventProcessor*.etl"]),
    info("{temp}\\DiagOutputDir", W, "Remote Desktop client diagnostics", "Where Microsoft's Remote Desktop client writes its debug traces, also when WSL runs it to show Linux GUI apps (WSLg).", "The traces in RdClientAutoTrace are safe to delete; the Temporary files card lists them once they take up space.", Info),
    locc("windows-update", UPDATE_DOWNLOADS, W, "Windows Update downloads", Safe, Contents, "", true),
    locc("windows-update", "{windir}\\ServiceProfiles\\NetworkService\\AppData\\Local\\Microsoft\\Windows\\DeliveryOptimization\\Cache", W, "Delivery Optimization cache", Safe, Cmd, "Delete-DeliveryOptimizationCache -Force", true),
    locc("windows-update", "{windir}\\SoftwareDistribution\\DeliveryOptimization", W, "Delivery Optimization cache", Safe, Cmd, "Delete-DeliveryOptimizationCache -Force", true),
    locc("windows-update", "{sys}\\$Windows.~BT", W, "Upgrade staging ($Windows.~BT)", Safe, Cmd, "Start-Process ms-settings:storagesense", false),
    locc("windows-update", "{sys}\\$Windows.~WS", W, "Upgrade staging ($Windows.~WS)", Safe, Cmd, "Start-Process ms-settings:storagesense", false),
    locc("windows-update", "{sys}\\$WinREAgent", W, "Recovery update staging", Safe, Delete, "", true),
    locc("windows-update", "{sys}\\ESD", W, "Upgrade ESD files", Safe, Delete, "", true),
    locc("crash-dumps", "{windir}\\MEMORY.DMP", W, "Kernel memory dump", Safe, Delete, "", true),
    locc("crash-dumps", "{windir}\\Minidump", W, "Minidumps", Safe, Contents, "", true),
    locc("crash-dumps", "{windir}\\LiveKernelReports", W, "Live kernel reports", Safe, Contents, "", true),
    locc("crash-dumps", "{pd}\\Microsoft\\Windows\\WER\\ReportArchive", W, "Error report archive", Safe, Contents, "", true),
    locc("crash-dumps", "{pd}\\Microsoft\\Windows\\WER\\ReportQueue", W, "Error report queue", Safe, Contents, "", true),
    loc("crash-dumps", "{local}\\CrashDumps", W, "App crash dumps", Safe, Contents),
    loc("crash-dumps", "{local}\\Microsoft\\Windows\\WER", W, "User error reports", Safe, Contents),
    // WSL's crash collector ([wsl2] crashDumpFolder, default %TEMP%\wsl-crashes); counted out of
    // "Temp (older than 7 days)" around it, which also goes around it when cleaning
    loc("crash-dumps", "{temp}\\wsl-crashes", W, "WSL crash dumps", Safe, Contents).about(
      "Crash dumps WSL writes when a program inside a distro or WSLg crashes. It keeps the newest 10 by default, and one dump can take several GB.",
      "Only useful for reporting a crash. `maxCrashDumpCount` in the [wsl2] section of %UserProfile%\\.wslconfig sets how many WSL keeps."),
    // WER LocalDumps of services land in the service account's profile
    locc("crash-dumps", "{windir}\\System32\\config\\systemprofile\\AppData\\Local\\CrashDumps", W, "Service crash dumps (SYSTEM)", Safe, Contents, "", true),
    locc("crash-dumps", "{windir}\\ServiceProfiles\\*\\AppData\\Local\\CrashDumps", W, "Service crash dumps ({star})", Safe, Contents, "", true),
    locc("driver-leftovers", "{sys}\\NVIDIA", W, "NVIDIA installer files", Safe, Delete, "", true),
    locc("driver-leftovers", "{sys}\\AMD", W, "AMD installer files", Safe, Delete, "", true),
    locc("driver-leftovers", "{pd}\\NVIDIA Corporation\\Downloader", W, "NVIDIA app downloads", Safe, Contents, "", true),
    locc("windows-logs", "{windir}\\Logs\\CBS", W, "Servicing logs", Review, Contents, "", true),
    loc("windows-logs", "{windir}\\Logs\\WindowsUpdate", W, "Update logs", Review, Contents),
    loc("windows-logs", "{windir}\\Panther", W, "Setup logs", Review, Contents),
    locc("win-pkg-caches", "{home}\\scoop\\cache", W, "Scoop cache", Safe, Delete, "scoop cache rm *", false),
    loc("win-pkg-caches", "{pd}\\chocolatey\\lib-bkp", W, "Chocolatey backups", Safe, Delete),
    loc("vms", "{home}\\VirtualBox VMs\\*", W, "", Review, Delete),
    loc("vms", "{home}\\Documents\\Virtual Machines\\*", W, "", Review, Delete),
    loc("vms", "{pd}\\Microsoft\\Windows\\Virtual Hard Disks", W, "Hyper-V disks", Review, Delete),
    loc("vms", "{local}\\Packages\\MicrosoftCorporationII.WindowsSubsystemForAndroid_*", W, "Windows Subsystem for Android (discontinued)", Review, Delete),
    loc("user-scratch", "{home}\\tmp*", W, "", Review, Delete),
    loc("user-scratch", "{home}\\temp*", W, "", Review, Delete),
    loc("user-scratch", "{home}\\scratch*", W, "", Review, Delete),
    loc("teams-office", "{local}\\Packages\\MSTeams_8wekyb3d8bbwe\\LocalCache", W, "Teams cache", Safe, Delete),
    loc("teams-office", "{roaming}\\Microsoft\\Teams", W, "Teams classic data", Safe, Delete),
    loc("teams-office", "{local}\\Microsoft\\Office\\16.0\\OfficeFileCache", W, "Office file cache", Safe, Delete),
    loc("media-caches", "{roaming}\\Adobe\\Common\\Media Cache Files", W, "Adobe media cache files", Safe, Contents),
    loc("media-caches", "{roaming}\\Adobe\\Common\\Media Cache", W, "Adobe media cache", Safe, Contents),
    loc("media-caches", "{roaming}\\Blackmagic Design\\DaVinci Resolve\\Support\\CacheClip", W, "DaVinci Resolve cache", Safe, Contents),
    // Knowledge-only locations
    info("{windir}\\Installer", W, "Windows Installer cache", "Copies of .msi/.msp packages Windows needs to repair, update or uninstall programs.", "Never delete files here manually; uninstall programs instead.", Info),
    // _Instances is the installer's list of installed instances: without it the
    // installer and vswhere no longer know Visual Studio is installed
    LocRule { group: "dev-installers", path: "{pd}\\Microsoft\\VisualStudio\\Packages", scope: W, label: "Visual Studio installer cache", safety: Safe, clean: Delete, cmd: None, admin: true,
      what: "Packages the Visual Studio Installer keeps after installing, for repairs and updates.",
      how: "Safe to delete; the installer downloads payloads again when a repair or update needs them. The _Instances folder (its record of installed instances) is always kept. Run `vs_installer.exe --nocache` (or set the KeepDownloadedPayloads policy to 0) so it stops keeping them.", mode: "", alts: &[], keep: &["_Instances"], keep_newest: &[] },
    info("{pd}\\Microsoft\\VisualStudio\\Packages\\_Instances", W, "Visual Studio instance records",
      "The Visual Studio Installer's record of every installed Visual Studio instance (state.json per instance), read by the installer, vswhere and build tools.",
      "Never delete it; Strata keeps it when cleaning the installer cache around it.", Info),
    info("{pd}\\Package Cache", W, "Package Cache", "Installer payloads (Visual Studio, .NET, VC++ redistributables) kept for repair and uninstall.", "Deleting breaks repair/uninstall of those products. Remove products you don't need instead.", Info),
    info("{windir}\\System32\\DriverStore", W, "Driver Store", "Every driver package ever staged on this PC, including old GPU drivers.", "Remove old packages with `pnputil /delete-driver oemNN.inf` (admin) or a DriverStore Explorer tool.", Info),
    info("{pf}\\WindowsApps", W, "Microsoft Store apps", "Installed Store and MSIX apps.", "Uninstall apps via Settings › Apps.", Info),
    info("{pd}\\Microsoft\\Search\\Data", W, "Windows Search index", "The search index database. Normally a few hundred MB.", "If it is many GB, rebuild it: Settings › Privacy & security › Searching Windows › Advanced indexing options › Rebuild.", Info),
    info("{local}\\Packages", W, "App data of Store/MSIX apps", "Per-app settings, caches and data of packaged apps (including WSL distros installed from the Store).", "Clean through each app or uninstall it.", Info),
    info("{local}\\Microsoft\\Outlook", W, "Outlook data", "Offline mailbox copies (.ost).", "Reduce 'Download email for the past' in Outlook account settings to shrink them.", Info),
    // ---------------- Linux (inside WSL) ----------------
    // Counterparts of Windows locations share their group; finish() gives each
    // distro its own card or merges them with Windows, as Env::wsl_cards says.
    locc("py-caches", "~/.cache/pip", L, "pip cache", Safe, Delete, "pip cache purge", false),
    locc("py-caches", "~/.cache/uv", L, "uv cache", Safe, Delete, "uv cache clean", false).modes("delete entire cache", UV_PRUNE),
    locc("js-caches", "~/.npm/_cacache", L, "npm cache", Safe, Delete, "npm cache clean --force", false),
    loc("js-caches", "~/.npm/_npx", L, "npx cache", Safe, Delete),
    locc("js-caches", "~/.local/share/pnpm/store", L, "pnpm store", Safe, Cmd, "pnpm store prune --store-dir {path}", false).modes("prune unused", PNPM_ALL),
    locc("js-caches", "~/.cache/yarn", L, "yarn cache", Safe, Delete, "yarn cache clean", false),
    locc("js-caches", "~/.bun/install/cache", L, "bun cache", Safe, Delete, "bun pm cache rm", false),
    locc("go-caches", "~/.cache/go-build", L, "Go build cache", Safe, Delete, "go clean -cache", false),
    locc("go-caches", "~/go/pkg/mod", L, "Go module cache", Rebuild, Cmd, "GOMODCACHE={envpath} go clean -modcache", false),
    loc("rust-caches", "~/.cargo/registry/src", L, "cargo extracted sources", Safe, Delete),
    loc("rust-caches", "~/.cargo/registry/cache", L, "cargo downloads", Safe, Delete),
    loc("rust-caches", "~/.cargo/git", L, "cargo git cache", Safe, Delete),
    loc("jvm-caches", "~/.gradle/caches", L, "Gradle caches", Safe, Delete),
    loc("jvm-caches", "~/.m2/repository", L, "Maven repository", Review, Delete),
    loc("dotnet-caches", "~/.nuget/packages", L, "NuGet packages", Safe, Delete),
    loc("js-caches", "~/.cache/ms-playwright", L, "Playwright browsers", Review, Delete),
    loc("js-caches", "~/.cache/puppeteer", L, "Puppeteer browsers", Review, Delete),
    loc("js-caches", "~/.cache/Cypress", L, "Cypress binaries", Safe, Delete),
    loc("js-caches", "~/.cache/node-gyp", L, "node-gyp headers", Safe, Delete),
    loc("js-caches", "~/.cache/deno", L, "deno cache", Safe, Delete),
    loc("py-caches", "~/.cache/pypoetry/cache", L, "poetry cache", Safe, Delete),
    loc("py-caches", "~/.cache/pypoetry/artifacts", L, "poetry artifacts", Safe, Delete),
    loc("python-venv", "~/.cache/pypoetry/virtualenvs/*", L, "", Rebuild, Delete),
    loc("python-venv", "~/.local/share/virtualenvs/*", L, "", Rebuild, Delete),
    loc("python-venv", "~/.virtualenvs/*", L, "", Rebuild, Delete),
    locc("conda-envs", "~/miniconda3/envs/*", L, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("conda-envs", "~/anaconda3/envs/*", L, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("conda-envs", "~/miniforge3/envs/*", L, "", Review, Delete, "conda env remove -p {path} -y", false),
    locc("conda-envs", "~/.conda/envs/*", L, "", Review, Delete, "conda env remove -p {path} -y", false),
    loc("py-caches", "~/.cache/rattler", L, "pixi / rattler cache", Safe, Delete),
    locc("py-caches", "~/miniconda3/pkgs", L, "conda packages", Safe, Cmd, CONDA_CLEAN_L, false),
    locc("py-caches", "~/anaconda3/pkgs", L, "conda packages", Safe, Cmd, CONDA_CLEAN_L, false),
    locc("py-caches", "~/miniforge3/pkgs", L, "conda packages", Safe, Cmd, CONDA_CLEAN_L, false),
    locc("py-caches", "~/.conda/pkgs", L, "conda packages", Safe, Cmd, CONDA_CLEAN_L, false),
    loc("electron-caches", "~/.vscode-server/data/CachedExtensionVSIXs", L, "VS Code extension downloads", Safe, Delete),
    loc("ml-caches", "~/.triton/cache", L, "Triton kernel cache", Safe, Delete),
    loc("ml-caches", "~/.cache/torch/kernels", L, "torch kernel cache", Safe, Delete),
    loc("ml-caches", "~/.cache/torch_extensions", L, "torch C++ extension builds", Safe, Delete),
    loc("ml-caches", "~/.nv/ComputeCache", L, "CUDA JIT cache", Safe, Delete),
    loc("ml-caches", "~/.cache/vllm", L, "vLLM compile cache", Safe, Delete),
    loc("ml-caches", "~/.cache/sccache", L, "sccache compiler cache", Safe, Delete),
    loc("electron-caches", "~/.cache/vscode-cpptools", L, "C/C++ IntelliSense cache", Safe, Delete),
    locc("ml-caches", "~/.cache/pre-commit", L, "pre-commit environments", Safe, Delete, "pre-commit clean", false).modes("delete all environments", PRE_COMMIT_GC_L),
    loc("ml-caches", "/tmp/torchinductor_*", L, "", Safe, Delete),
    loc("editor-data", "~/.cursor/worktrees/*/*", L, "", Review, Delete),
    loc("ml-toolkits", "/usr/local/cuda-*", L, "", Review, Clean::None),
    loc("ml-downloads", "~/.cache/torch/hub", L, "torch.hub weights", Review, Delete),
    loc("ml-downloads", "~/.cache/whisper", L, "Whisper models", Review, Delete),
    loc("ml-downloads", "~/.cache/modelscope", L, "ModelScope hub", Review, Delete),
    loc("ml-downloads", "~/.cache/kagglehub", L, "KaggleHub", Review, Delete),
    loc("ml-downloads", "~/.cache/huggingface/datasets", L, "Hugging Face datasets (Arrow cache)", Review, Delete),
    loc("ml-downloads", "~/.cache/huggingface/xet", L, "Hugging Face Xet chunk cache", Safe, Delete),
    locc("linux-system", "/var/cache/apt/archives", L, "apt package archives", Safe, Cmd, "apt-get clean", true).modes("delete all archives", APT_AUTOCLEAN),
    locc("linux-system", "/var/log/journal", L, "systemd journal", Safe, Cmd, "journalctl --vacuum-size=200M", true),
    loc("linux-system", "/var/crash", L, "crash reports", Safe, Contents),
    loc("linux-system", "/var/lib/systemd/coredump", L, "core dumps", Safe, Contents),
    loc("linux-system", "/tmp", L, "/tmp (older than 7 days)", Safe, OlderThan(7)),
    loc("linux-system", "/var/tmp", L, "/var/tmp (older than 30 days)", Safe, OlderThan(30)),
    loc("linux-system", "~/.local/share/Trash", L, "Trash", Safe, Contents),
    locc("docker-linux", "/var/lib/docker", L, "Docker engine data", Review, Cmd, "docker system df; docker system prune -f", true),
    info("/usr", L, "System programs", "Installed packages (apt, snap binaries).", "Remove packages with `sudo apt autoremove --purge` or `apt remove`.", Info),
    info("/mnt/wsl", L, "WSL shared mounts", "Mount points WSL shares between distros.", "Nothing to clean here.", Info),
];

const PKG_JSON: &[&str] = &["package.json"];

pub static NAMES: &[NameRule] = &[
    NameRule { group: "node_modules", names: &["node_modules"], marker: Marker::Sibling(PKG_JSON), safety: Rebuild, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule {
        group: "rust-target",
        names: &["target"],
        marker: Marker::SiblingOrChild(&["Cargo.toml"], &["CACHEDIR.TAG", ".rustc_info.json"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule { group: "maven-target", names: &["target"], marker: Marker::Sibling(&["pom.xml"]), safety: Rebuild, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule {
        group: "python-venv",
        names: &[".venv", "venv", "env", ".env", "virtualenv", ".virtualenv", "venv311", "venv312", ".venv-cpu", ".venv-gpu"],
        marker: Marker::Child(&["pyvenv.cfg"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule {
        group: "py-tool-caches",
        names: &["__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".hypothesis", ".tox", ".nox", ".ipynb_checkpoints", ".pyre", ".pytype"],
        marker: Marker::None,
        safety: Safe,
        clean: Delete,
        project: false,
        min_item: 0,
    },
    NameRule {
        group: "web-build",
        names: &[
            ".next",
            ".nuxt",
            ".svelte-kit",
            ".turbo",
            ".parcel-cache",
            ".docusaurus",
            ".expo",
            ".output",
            ".vercel",
            ".netlify",
            "storybook-static",
            ".angular",
            ".vite",
            ".astro",
            ".cache",
        ],
        marker: Marker::Sibling(PKG_JSON),
        safety: Safe,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule {
        group: "gradle-build",
        names: &["build", ".gradle", ".cxx", ".kotlin"],
        marker: Marker::Sibling(&["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule {
        group: "dotnet-build",
        names: &["bin", "obj"],
        marker: Marker::SiblingExt(&[".csproj", ".fsproj", ".vbproj", ".vcxproj"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule { group: "vs-cache", names: &[".vs"], marker: Marker::None, safety: Safe, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule {
        group: "cmake-build",
        names: &["build", "out", "cmake-build-debug", "cmake-build-release", "cmake-build-relwithdebinfo", "build-debug", "build-release", "_build"],
        marker: Marker::Child(&["CMakeCache.txt"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule {
        group: "game-engine",
        names: &["library"],
        marker: Marker::SiblingAndChild(&["ProjectSettings"], &["PackageCache", "ScriptAssemblies", "ArtifactDB", "Artifacts"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 16 << 20,
    },
    NameRule {
        group: "game-engine",
        names: &["intermediate", "deriveddatacache"],
        marker: Marker::SiblingExt(&[".uproject"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 16 << 20,
    },
    // an engine built from source (UnrealEngine\Engine next to GenerateProjectFiles.bat);
    // installed engines have no such file and ship libraries in Intermediate
    NameRule {
        group: "game-engine",
        names: &["intermediate", "deriveddatacache"],
        marker: Marker::ParentWithSibling(&["Engine"], &["GenerateProjectFiles.bat"]),
        safety: Rebuild,
        clean: Delete,
        project: false,
        min_item: 16 << 20,
    },
    NameRule {
        group: "misc-build",
        names: &[".zig-cache", "zig-cache", "zig-out"],
        marker: Marker::Sibling(&["build.zig"]),
        safety: Rebuild,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule { group: "misc-build", names: &[".dart_tool", "build"], marker: Marker::Sibling(&["pubspec.yaml"]), safety: Rebuild, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule { group: "misc-build", names: &[".build"], marker: Marker::Sibling(&["Package.swift"]), safety: Rebuild, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule { group: "misc-build", names: &["_build", "deps"], marker: Marker::Sibling(&["mix.exs"]), safety: Rebuild, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule { group: "misc-build", names: &[".stack-work", "dist-newstyle"], marker: Marker::None, safety: Rebuild, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule { group: "misc-build", names: &[".terraform"], marker: Marker::None, safety: Safe, clean: Delete, project: true, min_item: 1 << 20 },
    NameRule { group: "misc-build", names: &["unsloth_compiled_cache"], marker: Marker::None, safety: Safe, clean: Delete, project: true, min_item: 0 },
    NameRule {
        group: "coverage",
        names: &["coverage", "htmlcov", ".nyc_output"],
        marker: Marker::SiblingOrChild(&["package.json", "pyproject.toml", "setup.cfg", "pytest.ini", "tox.ini"], &["lcov.info", "index.html", "coverage-final.json"]),
        safety: Safe,
        clean: Delete,
        project: true,
        min_item: 1 << 20,
    },
    NameRule {
        group: "ml-runs",
        names: &["wandb"],
        marker: Marker::Child(&["run-*", "latest-run", "offline-run-*"]),
        safety: Review,
        clean: Delete,
        project: true,
        min_item: 16 << 20,
    },
    NameRule { group: "ml-runs", names: &["lightning_logs", "mlruns", "tb_logs"], marker: Marker::None, safety: Review, clean: Delete, project: true, min_item: 16 << 20 },
    NameRule {
        group: "steam",
        names: &["shadercache", "downloading", "temp"],
        marker: Marker::Parent(&["steamapps"]),
        safety: Safe,
        clean: Contents,
        project: false,
        min_item: 1 << 20,
    },
];

/// Folder names that do not count as "project activity".
pub static ARTIFACT_NAMES: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "env",
    "build",
    "dist",
    "out",
    ".next",
    ".nuxt",
    ".turbo",
    "bin",
    "obj",
    ".gradle",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    "coverage",
    ".parcel-cache",
    ".svelte-kit",
    ".angular",
    "cmake-build-debug",
    "cmake-build-release",
    ".dart_tool",
    ".build",
    "_build",
    "deps",
    ".stack-work",
    "dist-newstyle",
    "zig-cache",
    ".zig-cache",
    "zig-out",
    "library",
    "intermediate",
    "deriveddatacache",
    ".terraform",
    ".expo",
    ".vs",
    ".git",
    ".cxx",
    ".kotlin",
    ".idea",
    "wandb",
    "lightning_logs",
    "mlruns",
    ".cache",
];

pub static NAMED: &[Named] = &[
    Named { name: "pagefile.sys", root_only: true, title: "Page file", what: PAGEFILE_WHAT, how: PAGEFILE_HOW, safety: Info },
    Named { name: "hiberfil.sys", root_only: true, title: "Hibernation file", what: HIBERFIL_WHAT, how: HIBERFIL_HOW, safety: Info },
    Named {
        name: "swapfile.sys",
        root_only: true,
        title: "Swap file",
        what: "Used by Windows to swap suspended Store apps. Usually small (≤ 256 MB).",
        how: "Managed by Windows together with the page file.",
        safety: Info,
    },
    Named { name: "dumpstack.log*", root_only: true, title: "Boot-time crash log", what: "Written at boot for kernel crash handling. A few KB.", how: "", safety: Info },
    Named {
        name: "$mft",
        root_only: true,
        title: "NTFS Master File Table",
        what: "The index of every file on the volume: one 1 KB record per file ever created. It grows with the file count and never shrinks.",
        how: "Nothing to do; it is what Strata reads to scan so quickly.",
        safety: Info,
    },
    Named { name: "$logfile", root_only: true, title: "NTFS transaction log", what: "Journal NTFS uses to keep metadata consistent after crashes.", how: "", safety: Info },
    Named {
        name: "$extend",
        root_only: true,
        title: "NTFS extended metadata",
        what: "Holds the USN change journal, object ids, reparse point index and quotas.",
        how: "",
        safety: Info,
    },
    Named {
        name: "$usnjrnl",
        root_only: false,
        title: "USN change journal",
        what: "Log of recent file changes used by indexers, backup tools and Strata's live updates. Size-capped.",
        how: "Query with `fsutil usn queryjournal C:`.",
        safety: Info,
    },
    Named { name: "$secure", root_only: true, title: "NTFS security descriptors", what: "Shared ACL storage for all files.", how: "", safety: Info },
    Named { name: "$bitmap", root_only: true, title: "NTFS cluster bitmap", what: "One bit per cluster marking which are used.", how: "", safety: Info },
    Named { name: "$*", root_only: true, title: "NTFS metadata file", what: "Internal file of the NTFS filesystem.", how: "", safety: Info },
    Named { name: "system volume information", root_only: true, title: "System Volume Information", what: SHADOW_WHAT, how: SHADOW_HOW, safety: Info },
    Named {
        name: "$recycle.bin",
        root_only: true,
        title: "Recycle Bin",
        what: RECYCLE_WHAT,
        how: "Empty it from the desktop icon or with `Clear-RecycleBin -Force`.",
        safety: Safe,
    },
    Named {
        name: "windows",
        root_only: true,
        title: "Windows",
        what: "The operating system. Most of its size is the component store (WinSxS), drivers and installer caches.",
        how: "Use Strata's Windows insights or Settings › System › Storage › Cleanup recommendations.",
        safety: Info,
    },
    Named { name: "winsxs", root_only: false, title: "Component store (WinSxS)", what: WINSXS_WHAT, how: WINSXS_HOW, safety: Info },
    Named {
        name: "windows.old",
        root_only: true,
        title: "Previous Windows installation",
        what: "The previous Windows version, kept after an upgrade so you can go back. Removed automatically after 10 days.",
        how: "Settings › System › Storage › Temporary files › Previous Windows installation(s).",
        safety: Safe,
    },
    Named {
        name: "$windows.~bt",
        root_only: true,
        title: "Windows upgrade staging",
        what: "Temporary files of a Windows feature update.",
        how: "Removed by Disk Cleanup once the upgrade is done.",
        safety: Safe,
    },
    Named {
        name: "$winreagent",
        root_only: true,
        title: "Recovery environment update staging",
        what: "Temporary folder used while updating the Windows Recovery Environment.",
        how: "Safe to delete when no update is pending.",
        safety: Safe,
    },
    Named { name: "recovery", root_only: true, title: "Recovery files", what: "Windows Recovery Environment data on the system volume.", how: "Do not delete.", safety: Info },
    Named {
        name: "program files", root_only: true, title: "Program Files", what: "64-bit installed programs.", how: "Uninstall programs through Settings › Apps.", safety: Info
    },
    Named {
        name: "program files (x86)",
        root_only: true,
        title: "Program Files (x86)",
        what: "32-bit installed programs.",
        how: "Uninstall programs through Settings › Apps.",
        safety: Info,
    },
    Named {
        name: "programdata",
        root_only: true,
        title: "ProgramData",
        what: "Machine-wide application data: package caches, licenses, shared databases.",
        how: "Clean through the owning application.",
        safety: Info,
    },
    Named { name: "users", root_only: true, title: "User profiles", what: "One folder per account with documents, downloads and AppData.", how: "", safety: Info },
    Named {
        name: "appdata",
        root_only: false,
        title: "AppData",
        what: "Per-user application data. Local holds machine-specific caches, Roaming holds settings, LocalLow holds sandboxed app data.",
        how: "Most large folders here are caches; see the insights panel.",
        safety: Info,
    },
    Named {
        name: ".cache",
        root_only: false,
        title: "User cache folder",
        what: "XDG-style cache directory used by many cross-platform tools (Hugging Face, torch, pip, uv…).",
        how: "Contents are re-creatable; downloaded models may take long to fetch again.",
        safety: Review,
    },
    Named { name: "ext4.vhdx", root_only: false, title: "WSL distro disk", what: WSL_DISK_WHAT, how: SLACK_HOW, safety: Info },
    Named { name: "docker_data.vhdx", root_only: false, title: "Docker Desktop data disk", what: DOCKER_WHAT, how: DOCKER_HOW, safety: Review },
    Named {
        name: ".git",
        root_only: false,
        title: "Git repository data",
        what: "History and objects of a git repository. Large ones usually contain big binaries or many LFS objects.",
        how: "`git gc --prune=now` packs loose objects; `git lfs prune` drops old LFS versions.",
        safety: Review,
    },
    Named {
        name: "onedrive*",
        root_only: false,
        title: "OneDrive folder",
        what: "Files synced with OneDrive. Files marked 'Always keep on this device' use local space; cloud-only files do not.",
        how: "Right-click a folder › Free up space, or `attrib +U -P <folder> /S /D`.",
        safety: Info,
    },
];

// ---------------------------------------------------------------------------
// Shared explanation texts

pub const PAGEFILE_WHAT: &str = "Virtual memory backing store. Windows sizes it automatically based on RAM and crash dump settings.";
pub const PAGEFILE_HOW: &str = "Leave it system-managed unless it is unusually large; you can cap it under System › Advanced › Performance › Virtual memory. Disabling it entirely breaks crash dumps and some apps.";
pub const HIBERFIL_WHAT: &str = "Stores RAM contents for hibernate and Fast Startup. Full mode reserves about 40% of RAM.";
pub const HIBERFIL_HOW: &str =
    "`powercfg /h /type reduced` keeps Fast Startup with roughly half the size; `powercfg /h off` removes the file entirely and disables hibernate and Fast Startup.";
pub const WINSXS_WHAT: &str = "Windows component store. Most files are hard links shared with System32, so Explorer double counts them; Strata counts each file once.";
pub const WINSXS_HOW: &str =
    "Never delete manually. `Dism.exe /Online /Cleanup-Image /StartComponentCleanup` (admin) removes superseded components; `/AnalyzeComponentStore` reports what is reclaimable.";
pub const SHADOW_WHAT: &str = "System Restore points and volume shadow copies, plus indexing and dedup metadata.";
pub const SHADOW_HOW: &str = "Limit space under System Properties › System Protection › Configure, or `vssadmin resize shadowstorage /For=C: /On=C: /MaxSize=10%` (admin).";
pub const RECYCLE_WHAT: &str = "Files deleted with Explorer, kept until the bin is emptied or reaches its size limit.";
pub const DRIVERSTORE_WHAT: &str = "Windows keeps every driver package it ever installed, so each GPU driver update leaves the previous ~1 GB package behind.";
pub const DRIVERSTORE_HOW: &str = "List packages with `pnputil /enum-drivers /class Display` and remove old ones with `pnputil /delete-driver oemNN.inf` (admin). Never delete folders in FileRepository directly.";
pub const WSL_SPACE_NOTE: &str = "Space freed inside WSL returns to Windows only after the WSL disk is compacted (or trimmed, if sparse).";
pub const WSL_DISK_WHAT: &str = "Virtual disk holding a WSL 2 Linux filesystem. It grows as Linux writes data but does not shrink by itself when files are deleted.";
pub const WSL_ORPHAN_WHAT: &str = "A WSL-style virtual disk that no registered distro uses.";
pub const DOCKER_WHAT: &str = "Virtual disk of Docker Desktop's WSL 2 backend with all images, containers, volumes and build cache.";
pub const DOCKER_HOW: &str = "Pruning frees space inside the disk; Windows gets it back only after the .vhdx is compacted (quit Docker Desktop, `wsl --shutdown`, then diskpart compact). Docker Desktop must be running for the prune commands. Troubleshoot › Clean / Purge data deletes every image, container and volume.";
pub const SLACK_WHAT: &str =
    "Space allocated by the virtual disk file on Windows that the Linux filesystem no longer uses: blocks freed inside Linux but never returned to the host.";
pub const SLACK_HOW: &str = "Compact the disk to give the space back to Windows: trim inside Linux, `wsl --shutdown`, then diskpart compact (Strata's compact command does all three). Sparse disks only need the trim.";
pub const META_WHAT: &str = "Space used by the Linux filesystem itself: inode tables, journal and reserved blocks.";
pub const UNREAD_VOLUME_WHAT: &str = "A partition of the disk image that Strata does not look inside: its file system is not NTFS or ext4, it is encrypted, or it is damaged. It is listed with its full size, so the tree adds up to the disk.";
pub const UNACCOUNTED_WHAT: &str = "Used space on the volume that no readable file accounts for. Without administrator rights this includes folders that could not be opened; with them it is mostly filesystem reservations.";
pub const HF_WHAT: &str = "Models and datasets downloaded by transformers, diffusers and huggingface_hub, stored once per revision in the hub cache.";
pub const HF_HOW: &str = "Remove a repo with `hf cache rm model/<org>/<name> -y` (or delete its models--org--name folder); `hf cache prune -y` drops revisions no branch points to any more. Ages are download dates: a model loaded every day can still show as months old.";
pub const OLLAMA_WHAT: &str = "Model layers (blobs) of every model pulled with Ollama. Models share layers, so per-model sizes overlap.";
pub const OLLAMA_HOW: &str = "`ollama list` shows models, `ollama rm <name>` removes one; blobs no model references are deleted automatically.";
pub const LMSTUDIO_WHAT: &str = "GGUF and MLX models downloaded through LM Studio, grouped by publisher and repository.";
pub const RUSTUP_WHAT: &str = "Each toolchain (stable, beta, dated nightlies, cross targets) is a complete compiler, standard library and docs, typically 600 MB to 1.5 GB.";
pub const RUSTUP_HOW: &str = "`rustup toolchain list` then `rustup toolchain uninstall <name>`. Old dated nightlies are preselected.";
pub const VSCODE_SERVER_WHAT: &str = "Remote server builds installed into WSL by VS Code, Cursor or Windsurf: one folder per editor version.";
pub const JETBRAINS_WHAT: &str = "Per-version caches, indexes and logs of JetBrains IDEs.";
pub const DOWNLOADS_WHAT: &str = "Archives and disk images accumulate in Downloads long after they were used.";
pub const DOWNLOADS_HOW: &str = "Archives often have an extracted copy next to them; disk images can usually be downloaded again.";
pub const INSTALLERS_WHAT: &str = "Setup programs and packages (.exe, .msi, .msix and the like) stay in Downloads after the program is installed.";
pub const INSTALLERS_HOW: &str =
    "An installed program does not need its installer, and most can be downloaded again, often in a newer version. Keep the ones you could not get again.";
pub const COLD_WHAT: &str = "Large folders in your personal and project directories with no file modified in over a year.";
pub const MODEL_FILE_WHAT: &str =
    "Neural network weights (safetensors, GGUF, PyTorch checkpoints, ONNX). Usually re-downloadable from where they came from, unless you trained them.";
