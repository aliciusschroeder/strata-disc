//! The scripts a cleanup's commands run by, in terminal windows of their
//! own: bash inside a WSL distro, PowerShell on Windows. They write small
//! result files into the window's own folder, each complete once it is there:
//! `open.json` and `closed.json` (its first and last word), per command
//! `<i>.start.json` and `<i>.end.json` (when, its exit code or error), per
//! place inside WSL `p<i>.before.json` and `p<i>.after.json` (its size), and
//! `docker.txt` (Docker's figures before WSL is shut down).

use crate::insights;

/// A command of a window: its number in the run, and its text.
pub type Step = (usize, String);

/// The script of commands `steps` inside a distro, run by bash in the folder
/// for the result files. It measures `places` (index, Linux path) before the
/// first command and after the last. Alone in its window it also says when it
/// starts and ends, and waits for Enter.
pub fn bash_script(steps: &[Step], places: &[(usize, String)], alone: bool) -> String {
    let mut s = String::from("strata_dir=$PWD\nstrata_mark() { printf '%s\\n' \"$2\" > \"$strata_dir/$1.tmp\" && mv -f \"$strata_dir/$1.tmp\" \"$strata_dir/$1.json\"; }\n");
    if alone {
        s.push_str("trap 'strata_mark closed \"{}\"' EXIT\nstrata_mark open '{}'\n");
    }
    let measure = |when: &str| {
        let mut m = String::new();
        if !places.is_empty() {
            // (what is gone holds nothing; what cannot be measured stays unknown)
            m.push_str("strata_size() { if [ -e \"$2\" ]; then strata_kb=$(du -skx -- \"$2\" 2>/dev/null | cut -f1); else strata_kb=0; fi; strata_mark \"$1\" \"{\\\"kb\\\":${strata_kb:-null}}\"; }\n");
            m.push_str(&format!("echo; echo 'Measuring {when} the commands…'\n"));
        }
        for (i, p) in places {
            m.push_str(&format!("strata_size p{i}.{when} {}\n", insights::sh_arg(p)));
        }
        m
    };
    s.push_str(&measure("before"));
    for (i, t) in steps {
        let t = t.replace("\r\n", "\n");
        s.push_str(&format!("echo; printf '$ %s\\n' {}\nstrata_mark {i}.start \"{{\\\"at\\\":$(date +%s)}}\"\n", insights::sh_arg(&t)));
        // (on a line of its own: a command may end in a comment)
        s.push_str(&format!("{t}\nstrata_code=$?\nstrata_mark {i}.end \"{{\\\"code\\\":$strata_code,\\\"at\\\":$(date +%s)}}\"\n"));
    }
    s.push_str(&measure("after"));
    if alone {
        // out of the folder, which is removed now
        s.push_str("trap - EXIT\nstrata_mark closed '{}'\nrm -f -- \"$strata_dir/$0\"\ncd /\necho\nread -rp 'Done. Press Enter to close.' _\n");
    } else {
        s.push_str("rm -f -- \"$strata_dir/$0\"\n");
    }
    s
}

/// What a PowerShell window defines before its commands. `strata-run` tells a
/// command that failed by its exit code, by an error that stopped a statement
/// (caught by the trap `ps_step` puts around the command, which goes on with
/// the next statement as without it), or by its last statement failing.
const PS_HEAD: &str = r#"function strata-mark($n, $o) {
try {
$o.at = [long](((Get-Date).ToUniversalTime() - [datetime]'1970-01-01').TotalSeconds)
$f = Join-Path $strataDir $n
ConvertTo-Json -Compress $o | Set-Content -LiteralPath "$f.tmp" -Encoding UTF8 -ErrorAction Stop
Move-Item -LiteralPath "$f.tmp" -Destination "$f.json" -ErrorAction Stop
} catch { }
}
function strata-run($n, $t, $b) {
if (-not $t) { $s = "$b" -split "`n"; $t = $s[1..($s.Count - 2)] -join "`n" }
Write-Host ''; Write-Host "> $t" -ForegroundColor Cyan
strata-mark "$n.start" @{}
$had = $Error.Count
$global:strataErr = $null; $global:strataOk = $false; $global:LASTEXITCODE = $null
. $b
$code = $global:LASTEXITCODE
if (-not $global:strataOk -and -not $global:strataErr -and -not $code -and $Error.Count -gt $had) { $global:strataErr = "$($Error[0])" }
strata-mark "$n.end" @{ ok = $global:strataOk; code = $code; error = $global:strataErr }
}
"#;

/// Command `text` for a PowerShell window, shown as `title` (empty: as it is,
/// not written twice: the script goes on a command line of limited length).
pub fn ps_step(i: usize, title: &str, text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    format!("strata-run {i} {} {{ trap {{ $global:strataErr = \"$_\" }}\n{text}\n$global:strataOk = $? }}\n", insights::ps_single_quoted(title))
}

/// Runs script `name` (`bash_script`) in `dir` from a PowerShell window; when
/// WSL cannot even start it, its commands `steps` count as failed.
pub fn ps_wsl(distro: &str, root: bool, dir: &str, name: &str, steps: &[Step]) -> String {
    let Some(first) = steps.first() else { return String::new() };
    let all: Vec<String> = steps.iter().map(|s| s.0.to_string()).collect();
    format!(
        "wsl -d {} {}--cd {} -- bash {name}\n$c = $LASTEXITCODE; if (-not (Test-Path -LiteralPath (Join-Path $strataDir '{}.start.json'))) {{ foreach ($n in {}) {{ strata-mark \"$n.end\" @{{ ok = $false; code = $c; error = 'WSL could not start it' }} }} }}\n",
        insights::ps_arg(distro),
        if root { "-u root " } else { "" },
        insights::ps_single_quoted(dir),
        first.0,
        all.join(",")
    )
}

/// Docker's figures as they are once its commands ran and before it is stopped.
pub const PS_DOCKER: &str = "try { docker system df --format '{{json .}}' | Set-Content -LiteralPath (Join-Path $strataDir 'docker.txt') -Encoding UTF8 } catch { }\n";

/// The whole script of a PowerShell window: `body` with its result files in
/// `dir`. The last word comes also when the commands are stopped with Ctrl+C.
/// The empty trap has an error between the commands shown and passed over: the
/// `try` alone would end the script there.
pub fn ps_script(dir: &str, body: &str) -> String {
    format!(
        "$strataDir = {}\n{PS_HEAD}strata-mark 'open' @{{}}\ntry {{\n. {{\ntrap {{ }}\n{body}}}\n}} finally {{ strata-mark 'closed' @{{}} }}\nWrite-Host ''; Write-Host 'Done.' -ForegroundColor Green",
        insights::ps_single_quoted(dir)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_bash_script_reports_and_measures() {
        let d = std::env::temp_dir().join(format!("strata-cmdscript-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let place = d.join("it's a cache");
        std::fs::create_dir_all(&place).unwrap();
        std::fs::write(place.join("a"), vec![1u8; 300_000]).unwrap();
        let p = place.to_string_lossy().into_owned();
        let places = vec![(0, p.clone()), (1, d.join("gone").to_string_lossy().into_owned())];
        // what the script wrote, by file name (each a whole JSON object)
        let run = |alone: bool, steps: &[(usize, &str)]| -> std::collections::BTreeMap<String, serde_json::Value> {
            let steps: Vec<Step> = steps.iter().map(|s| (s.0, s.1.to_string())).collect();
            std::fs::write(d.join("run-0.sh"), bash_script(&steps, &places, alone)).unwrap();
            let o = std::process::Command::new("bash").arg("run-0.sh").current_dir(&d).stdin(std::process::Stdio::null()).output().unwrap();
            assert!(String::from_utf8_lossy(&o.stdout).contains(&format!("$ {}", steps[0].1)));
            let files: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
            let read = |p: &std::path::PathBuf| {
                let v = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                std::fs::remove_file(p).unwrap();
                (p.file_stem().unwrap().to_string_lossy().into_owned(), v)
            };
            // (a script the shell left before its end is still there)
            files.iter().filter(|p| !p.ends_with("run-0.sh")).map(read).collect()
        };
        let rm = format!("cd / && rm -f \"{p}/a\" # with a comment");
        let r = run(true, &[(0, &rm), (2, "echo 'x'\r\n(exit 3)"), (3, "definitely-not-a-program")]);
        assert!(!d.join("run-0.sh").exists());
        let names: Vec<&str> = r.keys().map(|k| k.as_str()).collect();
        assert_eq!(names, ["0.end", "0.start", "2.end", "2.start", "3.end", "3.start", "closed", "open", "p0.after", "p0.before", "p1.after", "p1.before"]);
        assert_eq!([&r["0.end"]["code"], &r["2.end"]["code"], &r["3.end"]["code"]], [0, 3, 127]);
        assert!(r["0.start"]["at"].as_i64().unwrap() > 1_700_000_000 && r["0.end"]["at"].as_i64() >= r["0.start"]["at"].as_i64());
        let kb = |n: &str| r[n]["kb"].as_i64().unwrap();
        assert!(kb("p0.before") - kb("p0.after") >= 290, "{r:?}");
        assert_eq!((kb("p1.before"), kb("p1.after")), (0, 0));
        // a command that ends the shell: the last word comes all the same, its own result and the rest do not
        let r = run(true, &[(0, "true"), (2, "exit 5"), (3, "true")]);
        assert!(r.contains_key("closed") && r.contains_key("2.start") && !r.contains_key("2.end") && !r.contains_key("3.start"));
        // inside the PowerShell window, opening and closing is left to that
        let r = run(false, &[(0, "true")]);
        assert!(r.contains_key("0.end") && !r.contains_key("open") && !r.contains_key("closed"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_powershell_script_wraps_each_command() {
        let body = ps_step(0, "", "npm cache clean --force")
            + &ps_wsl("Ubuntu", true, "C:\\it's", "run-0.sh", &[(1, "a".into()), (2, "b".into())])
            + PS_DOCKER
            + &ps_step(3, "compact Ubuntu", "x");
        let s = ps_script("C:\\it's\\1", &body);
        assert!(s.starts_with("$strataDir = 'C:\\it''s\\1'\n"));
        assert_eq!(s.matches("npm cache clean --force").count(), 1);
        assert!(s.contains("wsl -d Ubuntu -u root --cd 'C:\\it''s' -- bash run-0.sh\n") && s.contains("'1.start.json'") && s.contains("foreach ($n in 1,2)"));
        let at = |x: &str| s.find(x).unwrap_or_else(|| panic!("{x}"));
        assert!(
            at("strata-mark 'open'") < at("npm cache")
                && at("npm cache") < at("bash run-0.sh")
                && at("bash run-0.sh") < at("docker system df")
                && at("docker system df") < at("strata-run 3 'compact Ubuntu'")
        );
        assert!(at("trap { }") < at("npm cache"));
        assert!(at("strata-run 3") < at("finally { strata-mark 'closed'"));
        assert!(ps_wsl("Ubuntu", false, "C:\\", "x.sh", &[]).is_empty());
    }
}
