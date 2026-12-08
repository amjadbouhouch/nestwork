//! Parsers on fixtures, the fixed script texts, and the spawn path against
//! shims (never the real firewall).

use super::*;

// ---------------------------------------------------------------- scripts

/// The add script, word for word (plan §2.5). A change here is a change to
/// what the installer runs elevated: High review.
const GOLDEN_RULE_SCRIPT: &str = r#"& {
$ErrorActionPreference = 'Stop'
$name = 'Nestwork-Mesh-In'
$rules = @(Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object { $_.Name -eq $name })
if ($rules.Count -gt 1) { throw 'Multiple firewall rules own the Nestwork rule name.' }
if ($rules.Count -eq 1 -and $rules[0].Group -cne 'Nestwork') { throw 'An unrelated firewall rule owns the Nestwork rule name.' }
$p = @{ Direction = 'Inbound'; Action = 'Allow'; Enabled = 'True'; Profile = 'Any'; Protocol = 'Any'; LocalAddress = '200::/7'; RemoteAddress = '200::/7'; EdgeTraversalPolicy = 'Block' }
if ($rules.Count -eq 1) { $rules[0] | Set-NetFirewallRule @p } else { New-NetFirewallRule -Name $name -DisplayName 'Nestwork: your machines over Rayfish' -Group 'Nestwork' -PolicyStore PersistentStore @p | Out-Null }
}
"#;

const GOLDEN_RULE_REMOVE: &str = "Get-NetFirewallRule -Name 'Nestwork-Mesh-In' -PolicyStore \
PersistentStore -ErrorAction SilentlyContinue | Where-Object { $_.Group -ceq 'Nestwork' } | \
Remove-NetFirewallRule\n";

/// Every `$variable` in `script`.
fn variables(script: &str) -> Vec<String> {
    script
        .match_indices('$')
        .map(|(i, _)| {
            script[i + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
                .collect()
        })
        .collect()
}

#[test]
fn rule_scripts_are_the_fixed_text() {
    assert_eq!(WINDOWS_RULE_SCRIPT, GOLDEN_RULE_SCRIPT);
    assert_eq!(WINDOWS_RULE_REMOVE, GOLDEN_RULE_REMOVE);
    // The names in the text are the module's constants.
    for s in [
        WINDOWS_RULE_SCRIPT,
        WINDOWS_RULE_REMOVE,
        WINDOWS_CHECK_SCRIPT,
    ] {
        assert!(s.contains(&format!("'{RULE_NAME}'")), "{s}");
        assert!(s.contains(&format!("'{RULE_GROUP}'")), "{s}");
    }
    assert!(WINDOWS_RULE_SCRIPT.contains(&format!("-DisplayName '{RULE_DISPLAY_NAME}'")));
}

#[test]
fn scripts_have_nothing_to_fill_in_and_read_no_outside_input() {
    for s in [
        WINDOWS_RULE_SCRIPT,
        WINDOWS_RULE_REMOVE,
        WINDOWS_CHECK_SCRIPT,
    ] {
        // No Rust format holes or template markers: the constants are used
        // as they are, never through format!.
        for hole in ["{}", "{0", "{:", "{{", "}}", "%s", "%1", "@@", "${"] {
            assert!(!s.contains(hole), "{hole:?} in {s}");
        }
        assert!(s.is_ascii(), "{s}");
        // Only the scripts' own variables: no $env:, $args, $input, $Host,
        // $PSScriptRoot or other input from outside.
        for v in variables(s) {
            assert!(
                [
                    "ErrorActionPreference",
                    "name",
                    "rules",
                    "p",
                    "_",
                    "r",
                    "rule",
                    "public"
                ]
                .contains(&v.as_str()),
                "unexpected variable ${v} in {s}"
            );
        }
        for word in [
            "Read-Host",
            "Invoke-Expression",
            "iex ",
            "Start-Process",
            "-EncodedCommand",
        ] {
            assert!(!s.contains(word), "{word} in {s}");
        }
    }
    // Each variable the add and remove scripts use is set in the script.
    for v in variables(WINDOWS_RULE_SCRIPT) {
        assert!(
            v == "_" || WINDOWS_RULE_SCRIPT.contains(&format!("${v} =")),
            "${v} used but not set"
        );
    }
}

#[test]
fn group_is_compared_case_sensitively() {
    // A rule in group `NESTWORK` is not ours: -ceq / -cne, never -eq / -ne.
    for s in [
        WINDOWS_RULE_SCRIPT,
        WINDOWS_RULE_REMOVE,
        WINDOWS_CHECK_SCRIPT,
    ] {
        for loose in [".Group -eq", ".Group -ne", ".Group -ieq", ".Group -ine"] {
            assert!(!s.contains(loose), "{loose} in {s}");
        }
    }
    assert!(WINDOWS_RULE_SCRIPT.contains("$rules[0].Group -cne 'Nestwork'"));
    assert!(WINDOWS_RULE_REMOVE.contains("$_.Group -ceq 'Nestwork'"));
    assert!(WINDOWS_CHECK_SCRIPT.contains("$r[0].Group -cne 'Nestwork'"));
}

#[test]
fn rule_script_has_the_planned_fields() {
    for field in [
        "Direction = 'Inbound'",
        "Action = 'Allow'",
        "Enabled = 'True'",
        "Profile = 'Any'",
        "Protocol = 'Any'",
        "LocalAddress = '200::/7'",
        "RemoteAddress = '200::/7'",
        "EdgeTraversalPolicy = 'Block'",
        "-Group 'Nestwork'",
        "-PolicyStore PersistentStore",
    ] {
        assert!(WINDOWS_RULE_SCRIPT.contains(field), "{field}");
    }
    // Not scoped to an adapter alias (unproved for a missing adapter).
    assert!(!WINDOWS_RULE_SCRIPT.contains("InterfaceAlias"));
    // One block, so a pasted copy stops at a throw.
    assert!(WINDOWS_RULE_SCRIPT.starts_with("& {\n"));
    assert!(WINDOWS_RULE_SCRIPT.ends_with("\n}\n"));
}

#[test]
fn check_script_only_reads() {
    for verb in [
        "Set-",
        "New-NetFirewall",
        "Remove-",
        "Enable-",
        "Disable-",
        "Rename-",
        "Copy-",
        "netsh",
        "Out-File",
        ">",
    ] {
        assert!(!WINDOWS_CHECK_SCRIPT.contains(verb), "{verb}");
    }
    // One line: passed as one `-Command` argument.
    assert!(!WINDOWS_CHECK_SCRIPT.contains('\n'));
}

// ---------------------------------------------------------------- parsers

#[test]
fn powershell_answers() {
    let cases: [(&[u8], Option<PsReport>); 10] = [
        (
            b"nestwork-host-fw rule=present public=1\r\n",
            Some(PsReport {
                rule: PsRule::Present,
                public_on: Some(true),
            }),
        ),
        (
            b"nestwork-host-fw rule=missing public=1\r\n",
            Some(PsReport {
                rule: PsRule::Missing,
                public_on: Some(true),
            }),
        ),
        (
            b"nestwork-host-fw rule=missing public=0\r\n",
            Some(PsReport {
                rule: PsRule::Missing,
                public_on: Some(false),
            }),
        ),
        (
            b"nestwork-host-fw rule=disabled public=1\n",
            Some(PsReport {
                rule: PsRule::Disabled,
                public_on: Some(true),
            }),
        ),
        (
            b"nestwork-host-fw rule=other public=1",
            Some(PsReport {
                rule: PsRule::Other,
                public_on: Some(true),
            }),
        ),
        (
            b"nestwork-host-fw rule=error public=-1\r\n",
            Some(PsReport {
                rule: PsRule::Error,
                public_on: None,
            }),
        ),
        // GpoBoolean NotConfigured (2): not a yes or no.
        (
            b"warning: something\r\nnestwork-host-fw rule=present public=2\r\n",
            Some(PsReport {
                rule: PsRule::Present,
                public_on: None,
            }),
        ),
        // A word the script never prints: treated as an error.
        (
            b"nestwork-host-fw rule=weird public=1\r\n",
            Some(PsReport {
                rule: PsRule::Error,
                public_on: Some(true),
            }),
        ),
        // PowerShell's own error, no answer line.
        ("Get-NetFirewallRule : Accès refusé.\r\n".as_bytes(), None),
        (b"nestwork-host-fw public=1\r\n", None),
    ];
    for (out, want) in cases {
        assert_eq!(
            parse_powershell(out),
            want,
            "{}",
            String::from_utf8_lossy(out)
        );
    }
    assert_eq!(parse_powershell(b""), None);
    // The marker must be the line's first word.
    assert_eq!(
        parse_powershell(b"echo nestwork-host-fw rule=present public=1"),
        None
    );
}

/// `netsh advfirewall firewall show rule name=…` for the rule, English.
const NETSH_EN_PRESENT: &str = "\r\n\
Rule Name:                            Nestwork: your machines over Rayfish\r\n\
----------------------------------------------------------------------\r\n\
Enabled:                              Yes\r\n\
Direction:                            In\r\n\
Profiles:                             Domain,Private,Public\r\n\
Grouping:                             Nestwork\r\n\
LocalIP:                              200::/7\r\n\
RemoteIP:                             200::/7\r\n\
Protocol:                             Any\r\n\
Edge traversal:                       No\r\n\
Action:                               Allow\r\n\
Ok.\r\n\r\n";

const NETSH_EN_MISSING: &str = "\r\nNo rules match the specified criteria.\r\n\r\n";

/// The same in French, as netsh writes it (OEM code page 850: `è` = 0x8A,
/// `é` = 0x82), shaped like this machine's real output.
fn netsh_fr_present() -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"\r\nNom de la r\x8Agle :                     ");
    v.extend_from_slice(b"Nestwork: your machines over Rayfish\r\n");
    v.extend_from_slice(
        b"----------------------------------------------------------------------\r\n",
    );
    v.extend_from_slice(b"Activ\x82 :                              Oui\r\n");
    v.extend_from_slice(b"Direction :                           Actif\r\n");
    v.extend_from_slice(b"Profiles :                            Domaine,Priv\x82,Public\r\n");
    v.extend_from_slice(b"Groupement :                          Nestwork\r\n");
    v.extend_from_slice(b"LocalIP :                             200::/7\r\n");
    v.extend_from_slice(b"RemoteIP :                            200::/7\r\n");
    v.extend_from_slice(b"Protocole :                           Tout\r\n");
    v.extend_from_slice(b"Travers\x82e lat\x82rale :                  Non\r\n");
    v.extend_from_slice(b"Action :                              Autoriser\r\n");
    v.extend_from_slice(b"Ok.\r\n\r\n");
    v
}

fn netsh_fr_missing() -> Vec<u8> {
    b"\r\nAucune r\x8Agle ne correspond aux crit\x8Ares sp\x82cifi\x82s.\r\n\r\n".to_vec()
}

#[test]
fn netsh_answers_in_english_and_french() {
    let fr_present = netsh_fr_present();
    let fr_missing = netsh_fr_missing();
    let other_group = NETSH_EN_PRESENT.replace(
        "Grouping:                             Nestwork",
        "Grouping:                             Other",
    );
    let cases: [(Option<i32>, &[u8], bool, RuleState); 12] = [
        (
            Some(0),
            NETSH_EN_PRESENT.as_bytes(),
            true,
            RuleState::Present,
        ),
        (Some(0), &fr_present, true, RuleState::Present),
        // Present needs no proof that netsh reads: it showed the rule.
        (Some(0), &fr_present, false, RuleState::Present),
        (
            Some(1),
            NETSH_EN_MISSING.as_bytes(),
            true,
            RuleState::Missing,
        ),
        (Some(1), &fr_missing, true, RuleState::Missing),
        // Missing only when the same user just listed rules with netsh.
        (Some(1), &fr_missing, false, RuleState::Unknown),
        // Another rule with our display name, in another group.
        (Some(0), other_group.as_bytes(), true, RuleState::Unknown),
        // An error with details (a `key: value` line), or several lines.
        (
            Some(1),
            b"\r\nThe following command was not found: advfirewall x.\r\n",
            true,
            RuleState::Unknown,
        ),
        (
            Some(1),
            b"line one\r\nline two\r\n",
            true,
            RuleState::Unknown,
        ),
        (Some(1), b"", true, RuleState::Unknown),
        // Killed or other exit codes.
        (None, NETSH_EN_MISSING.as_bytes(), true, RuleState::Unknown),
        (
            Some(5),
            NETSH_EN_MISSING.as_bytes(),
            true,
            RuleState::Unknown,
        ),
    ];
    for (code, out, reads, want) in cases {
        assert_eq!(
            parse_netsh(code, out, reads),
            want,
            "{code:?} {reads}\n{}",
            String::from_utf8_lossy(out)
        );
    }
}

/// The start of `netsh advfirewall firewall show rule name=all dir=in`,
/// French, cut at the output cap in the middle of a block.
fn netsh_fr_listing_cut() -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"\r\nNom de la r\x8Agle :                     Microsoft Store\r\n");
    v.extend_from_slice(
        b"----------------------------------------------------------------------\r\n",
    );
    v.extend_from_slice(b"Activ\x82 :                              Oui\r\n");
    v.extend_from_slice(b"Direction :                           Actif\r\n");
    v.extend_from_slice(b"Profiles :                            Domaine,Pri");
    v
}

#[test]
fn rule_listing_proof() {
    let fr_cut = netsh_fr_listing_cut();
    let cases: [(Option<i32>, bool, &[u8], bool); 9] = [
        // A whole listing (English), or its start cut at the cap (French).
        (Some(0), false, NETSH_EN_PRESENT.as_bytes(), true),
        (None, true, &fr_cut, true),
        // Refused: one line, no block, whatever the exit code.
        (
            Some(1),
            false,
            b"\r\nThe requested operation requires elevation (Run as administrator).\r\n\r\n",
            false,
        ),
        (
            Some(0),
            false,
            b"\r\nImpossible de contacter le service de pare-feu.\r\n",
            false,
        ),
        // A colon in an error is not a block: no line of dashes before it.
        (
            Some(0),
            false,
            b"Error: 0x80070005\r\nAccess is denied.\r\n",
            false,
        ),
        // Dashes but nothing after them, or a short dash line.
        (
            Some(0),
            false,
            b"Rule Name: x\r\n------------------------\r\n",
            false,
        ),
        (
            Some(0),
            false,
            b"Rule Name: x\r\n-----\r\nEnabled: Yes\r\n",
            false,
        ),
        // A block, but netsh failed or was killed before the cap.
        (Some(1), false, NETSH_EN_PRESENT.as_bytes(), false),
        (None, false, &fr_cut, false),
    ];
    for (code, cut, out, want) in cases {
        assert_eq!(
            listing_proof(code, cut, out),
            want,
            "{code:?} {cut}\n{}",
            String::from_utf8_lossy(out)
        );
    }
}

/// Get-NetFirewallRule refused, `netsh show rule` refused too with one
/// line and no colon, the profile read fine: no "missing" claim.
#[test]
fn rule_listing_refused_profile_read_ok_is_unknown() {
    let refused = b"\r\nThe requested operation requires elevation (Run as administrator).\r\n";
    let lists = listing_proof(Some(1), false, refused);
    assert!(!lists);
    assert_eq!(parse_netsh(Some(1), refused, lists), RuleState::Unknown);
    assert_eq!(
        parse_netsh(Some(1), &netsh_fr_missing(), lists),
        RuleState::Unknown
    );
}

#[test]
fn if_inet6_lines() {
    let text = "\
00000000000000000000000000000001 01 80 10 80       lo
fe80000000000000a00027fffe4e8d10 02 40 20 80   enp0s3
fd000000000000000000000000010001 05 40 00 c0 rayfish3
fd000000000000000000000000020001 06 40 00 c0   wg0
fd0000000000000000000000000300
";
    let home = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 1, 1);
    let other = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 2, 1);
    let cut = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 3, 0);
    assert_eq!(
        parse_if_inet6(text, &[home]),
        Interface::Checked("rayfish3".into())
    );
    // The address is on an interface not named rayfishN.
    assert_eq!(parse_if_inet6(text, &[other]), Interface::Unchecked);
    // A cut last line, or no address at all.
    assert_eq!(parse_if_inet6(text, &[cut]), Interface::Unchecked);
    assert_eq!(parse_if_inet6(text, &[]), Interface::Unchecked);
    assert_eq!(parse_if_inet6("", &[home]), Interface::Unchecked);
    assert_eq!(
        parse_if_inet6(
            "zz000000000000000000000000010001 05 40 00 c0 rayfish0",
            &[home]
        ),
        Interface::Unchecked
    );
    assert_eq!(Interface::Unchecked.name(), "rayfish0");
    assert_eq!(Interface::Checked("rayfish3".into()).name(), "rayfish3");
}

#[test]
fn only_rayfish_and_one_to_three_digits_is_a_name() {
    for ok in ["rayfish0", "rayfish7", "rayfish12", "rayfish999"] {
        assert!(is_rayfish_name(ok), "{ok}");
    }
    for bad in [
        "rayfish",
        "rayfish1000",
        "rayfish-1",
        "rayfish0;rm",
        "rayfish 0",
        "Rayfish0",
        "tun0",
        "rayfish٣",
        "",
    ] {
        assert!(!is_rayfish_name(bad), "{bad}");
    }
}

#[test]
fn systemctl_is_active_answers() {
    let cases: [(Option<i32>, &[u8], Unit); 9] = [
        (Some(0), b"active\n", Unit::Active),
        (Some(3), b"inactive\n", Unit::Inactive),
        (Some(3), b"failed\n", Unit::Inactive),
        (Some(4), b"unknown\n", Unit::Inactive),
        (Some(3), b"activating\n", Unit::Unknown),
        (Some(0), b"reloading\n", Unit::Unknown),
        // "active" with a failing exit code: not trusted.
        (Some(1), b"active\n", Unit::Unknown),
        (Some(1), b"", Unit::Unknown),
        (None, b"active\n", Unit::Unknown),
    ];
    for (code, out, want) in cases {
        assert_eq!(parse_is_active(code, out), want, "{code:?} {out:?}");
    }
}

#[test]
fn ufw_settings_file() {
    let cases = [
        ("ENABLED=yes\n", Some(true)),
        ("ENABLED=no\n", Some(false)),
        (
            "# /etc/ufw/ufw.conf\n#\nENABLED=\"yes\"\nLOGLEVEL=low\n",
            Some(true),
        ),
        ("ENABLED='NO'\n", Some(false)),
        ("  ENABLED=no  \r\n", Some(false)),
        ("#ENABLED=yes\n", None),
        ("ENABLED=maybe\n", None),
        ("LOGLEVEL=low\n", None),
        ("", None),
        // The last one counts.
        ("ENABLED=no\nENABLED=yes\n", Some(true)),
    ];
    for (text, want) in cases {
        assert_eq!(ufw_enabled(text), want, "{text:?}");
    }
}

#[test]
fn advice_only_when_the_check_says_so() {
    let win = |rule, public_on| HostFirewall::Windows(WindowsFirewall { rule, public_on });
    let cases = [
        (
            win(RuleState::Missing, Some(true)),
            Some(Advice::WindowsRule),
        ),
        (win(RuleState::Missing, Some(false)), None),
        (win(RuleState::Missing, None), None),
        (win(RuleState::Present, Some(true)), None),
        (win(RuleState::Unknown, Some(true)), None),
        (win(RuleState::Unknown, None), None),
        (HostFirewall::NotChecked, None),
    ];
    for (fw, want) in cases {
        assert_eq!(fw.advice(), want, "{fw:?}");
    }
    for ufw in [Unit::Active, Unit::Inactive, Unit::Unknown] {
        for firewalld in [Unit::Active, Unit::Inactive, Unit::Unknown] {
            let fw = HostFirewall::Linux(LinuxFirewall { ufw, firewalld });
            let (u, f) = (ufw == Unit::Active, firewalld == Unit::Active);
            let want = (u || f).then_some(Advice::Linux {
                ufw: u,
                firewalld: f,
            });
            assert_eq!(fw.advice(), want, "{fw:?}");
        }
    }
}

#[tokio::test]
async fn interface_from_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("if_inet6");
    std::fs::write(
        &path,
        "fd000000000000000000000000010001 05 40 00 c0 rayfish0\n",
    )
    .unwrap();
    let home = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(
        interface_from(&path, &[home]).await,
        Interface::Checked("rayfish0".into())
    );
    assert_eq!(
        interface_from(&dir.path().join("none"), &[home]).await,
        Interface::Unchecked
    );
}

/// In this (unit test) build `test-boundary` is off, and the real check is
/// never run by tests; this asserts nothing about the firewall, only that
/// the shim-less test build of the CLI (`test-boundary`) checks nothing.
#[cfg(feature = "test-boundary")]
#[tokio::test]
async fn test_build_without_shims_checks_nothing() {
    // The variable is never set in this test process.
    assert!(std::env::var_os(HOST_FW_TEST_ENV).is_none());
    assert_eq!(check().await, HostFirewall::NotChecked);
    assert_eq!(interface(&[]).await, Interface::Unchecked);
}

// ------------------------------------------------------- spawn path (Unix)

#[cfg(unix)]
mod unix {
    use super::*;
    use std::time::Instant;

    /// `/bin/sh -c <script> systemctl <args…>`: `$1` = `is-active`, `$2` =
    /// the unit.
    fn sh(script: &str, deadline: Duration) -> LinuxProbe {
        LinuxProbe {
            systemctl: Some(Program::new("/bin/sh", &["-c", script, "systemctl"])),
            ufw_conf: "/nonexistent/ufw.conf".into(),
            deadline,
        }
    }

    #[tokio::test]
    async fn ufw_active_firewalld_not_installed() {
        let probe = sh(
            r#"[ "$1" = is-active ] || exit 9
               if [ "$2" = ufw ]; then echo active; exit 0; fi
               echo unknown; exit 4"#,
            DEADLINE,
        );
        let fw = check_linux(&probe).await;
        assert_eq!(
            fw,
            LinuxFirewall {
                ufw: Unit::Active,
                firewalld: Unit::Inactive
            }
        );
        assert!(HostFirewall::Linux(fw).advice().is_some());
    }

    #[tokio::test]
    async fn both_inactive_means_no_hint() {
        let fw = check_linux(&sh("echo inactive; exit 3", DEADLINE)).await;
        assert_eq!(HostFirewall::Linux(fw).advice(), None, "{fw:?}");
    }

    #[tokio::test]
    async fn no_systemctl_is_skipped() {
        let probe = LinuxProbe {
            systemctl: None,
            ufw_conf: UFW_CONF.into(),
            deadline: DEADLINE,
        };
        let fw = check_linux(&probe).await;
        assert_eq!(fw.ufw, Unit::Unknown);
        assert_eq!(fw.firewalld, Unit::Unknown);
        assert_eq!(HostFirewall::Linux(fw).advice(), None);
        // A path that does not exist: cannot start, unknown.
        let probe = LinuxProbe {
            systemctl: Some(Program::new("/nonexistent/systemctl", &[])),
            ufw_conf: UFW_CONF.into(),
            deadline: DEADLINE,
        };
        assert_eq!(check_linux(&probe).await.ufw, Unit::Unknown);
    }

    #[tokio::test]
    async fn hung_systemctl_is_cut_at_the_deadline() {
        let start = Instant::now();
        let fw = check_linux(&sh("exec sleep 60", Duration::from_secs(1))).await;
        let took = start.elapsed();
        assert_eq!(fw.ufw, Unit::Unknown);
        assert_eq!(fw.firewalld, Unit::Unknown);
        // Without the deadline this takes 60 s.
        assert!(took < Duration::from_secs(30), "{took:?}");
    }

    #[tokio::test]
    async fn endless_output_is_cut_at_the_cap() {
        let start = Instant::now();
        let fw = check_linux(&sh("exec yes active", Duration::from_secs(20))).await;
        assert_eq!(fw.ufw, Unit::Unknown);
        // The cap, not the deadline, ended it.
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[tokio::test]
    async fn shim_file_is_run_by_sh() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("systemctl");
        // Not executable: /bin/sh reads it.
        std::fs::write(
            &script,
            "if [ \"$2\" = firewalld ]; then echo active; exit 0; fi\necho inactive; exit 3\n",
        )
        .unwrap();
        let fw = check_linux(&LinuxProbe::shim(&script, &dir.path().join("ufw.conf"))).await;
        assert_eq!(
            fw,
            LinuxFirewall {
                ufw: Unit::Inactive,
                firewalld: Unit::Active
            }
        );
    }

    /// Ubuntu's ufw.service stays active while ufw is turned off.
    #[tokio::test]
    async fn active_ufw_service_turned_off_in_its_settings_is_inactive() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("systemctl");
        std::fs::write(&script, "echo active\nexit 0\n").unwrap();
        let conf = dir.path().join("ufw.conf");
        for (text, want) in [
            ("# comment\nENABLED=no\nLOGLEVEL=low\n", Unit::Inactive),
            ("ENABLED=yes\n", Unit::Active),
            // No such line, or no file: the service's answer stands.
            ("LOGLEVEL=low\n", Unit::Active),
        ] {
            std::fs::write(&conf, text).unwrap();
            let fw = check_linux(&LinuxProbe::shim(&script, &conf)).await;
            assert_eq!(fw.ufw, want, "{text}");
            assert_eq!(fw.firewalld, Unit::Active);
        }
        let fw = check_linux(&LinuxProbe::shim(&script, &dir.path().join("none"))).await;
        assert_eq!(fw.ufw, Unit::Active);
    }

    #[tokio::test]
    async fn system_probe_uses_an_absolute_systemctl() {
        // Reads only whether the file exists; runs nothing.
        let probe = LinuxProbe::system().await;
        if let Some(p) = probe.systemctl {
            assert!(p.exe.is_absolute(), "{p:?}");
            assert!(p.args.is_empty());
        }
        assert_eq!(probe.ufw_conf, Path::new("/etc/ufw/ufw.conf"));
    }
}

// ---------------------------------------------------- spawn path (Windows)

#[cfg(windows)]
mod windows {
    use super::*;
    use std::time::Instant;

    fn powershell() -> PathBuf {
        WindowsProbe::system().powershell.exe
    }

    /// Whether the check's answer would show the hint.
    fn hint(fw: WindowsFirewall) -> bool {
        HostFirewall::Windows(fw).advice().is_some()
    }

    /// A probe whose PowerShell and netsh are the script `body`.
    fn shim(dir: &Path, body: &str, deadline: Duration) -> WindowsProbe {
        let path = dir.join("shim.ps1");
        std::fs::write(&path, body).unwrap();
        WindowsProbe {
            deadline,
            ..WindowsProbe::shim(&path)
        }
    }

    #[test]
    fn system_probe_is_absolute_and_reads_only() {
        let p = WindowsProbe::system();
        assert!(p.powershell.exe.is_absolute());
        assert!(
            p.powershell
                .exe
                .ends_with(r"System32\WindowsPowerShell\v1.0\powershell.exe")
        );
        assert_eq!(
            p.powershell.args,
            [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                WINDOWS_CHECK_SCRIPT
            ]
            .map(std::ffi::OsString::from)
        );
        assert!(p.netsh.exe.ends_with(r"System32\netsh.exe"));
        assert!(p.netsh.exe.is_absolute());
        assert_eq!((p.deadline, p.total), (WINDOWS_DEADLINE, WINDOWS_TOTAL));
    }

    #[tokio::test]
    async fn rule_missing_and_firewall_on_gives_the_hint() {
        let dir = tempfile::tempdir().unwrap();
        let fw = check_windows(&shim(
            dir.path(),
            "'nestwork-host-fw rule=missing public=1'",
            WINDOWS_DEADLINE,
        ))
        .await;
        assert_eq!(
            fw,
            WindowsFirewall {
                rule: RuleState::Missing,
                public_on: Some(true)
            }
        );
        assert!(hint(fw));
    }

    #[tokio::test]
    async fn rule_present_or_firewall_off_gives_none() {
        let dir = tempfile::tempdir().unwrap();
        for (body, rule, public_on) in [
            (
                "'nestwork-host-fw rule=present public=1'",
                RuleState::Present,
                Some(true),
            ),
            (
                "'nestwork-host-fw rule=missing public=0'",
                RuleState::Missing,
                Some(false),
            ),
        ] {
            let fw = check_windows(&shim(dir.path(), body, WINDOWS_DEADLINE)).await;
            assert_eq!(fw, WindowsFirewall { rule, public_on });
            assert!(!hint(fw), "{fw:?}");
        }
    }

    /// The rule listing a netsh shim prints for `name=all dir=in`.
    const LISTING: &str = "if ($args -contains 'name=all') { if ($args[-1] -ne 'dir=in') { exit 8 }; \
         'Nom de la regle :   Microsoft Store'; ('-' * 70); 'Active :   Oui'; 'Ok.'; exit 0 }";

    /// Get-NetFirewallRule denied: netsh answers (here in French words).
    #[tokio::test]
    async fn access_denied_falls_back_to_netsh() {
        let dir = tempfile::tempdir().unwrap();
        let body = |rule_exit: u8, rule_text: &str| {
            format!(
                "if ($args[0] -ne 'netsh') {{ 'nestwork-host-fw rule=error public=1'; exit 0 }}\n\
                 {LISTING}\n\
                 if ($args[-1] -ne 'name=Nestwork: your machines over Rayfish') {{ exit 7 }}\n\
                 {rule_text}\nexit {rule_exit}\n"
            )
        };
        let missing = body(
            1,
            "''; 'Aucune regle ne correspond aux criteres specifies.'",
        );
        let fw = check_windows(&shim(dir.path(), &missing, WINDOWS_DEADLINE)).await;
        assert_eq!(fw.rule, RuleState::Missing, "{fw:?}");
        assert!(hint(fw));

        let present = body(
            0,
            "'Nom de la regle :   Nestwork: your machines over Rayfish'; '-----'; \
             'Groupement :   Nestwork'; 'Ok.'",
        );
        let fw = check_windows(&shim(dir.path(), &present, WINDOWS_DEADLINE)).await;
        assert_eq!(fw.rule, RuleState::Present, "{fw:?}");
        assert!(!hint(fw));

        // netsh may not list rules either (one line, no colon): no claim.
        let no_proof = missing.replace(
            LISTING,
            "if ($args -contains 'name=all') { 'Operation refusee.'; exit 1 }",
        );
        assert_ne!(no_proof, missing);
        let fw = check_windows(&shim(dir.path(), &no_proof, WINDOWS_DEADLINE)).await;
        assert_eq!(fw.rule, RuleState::Unknown, "{fw:?}");
        assert!(!hint(fw));
    }

    /// PowerShell and netsh together stay within `total`: netsh gets only
    /// what is left, and none when too little is.
    #[tokio::test]
    async fn the_whole_check_stays_within_its_total() {
        let dir = tempfile::tempdir().unwrap();
        // netsh hangs: cut when the total runs out, not at its own 8 s.
        let body = "if ($args[0] -eq 'netsh') { Start-Sleep -Seconds 60 }\n\
                    'nestwork-host-fw rule=error public=1'";
        let probe = WindowsProbe {
            total: Duration::from_secs(4),
            ..shim(dir.path(), body, WINDOWS_DEADLINE)
        };
        let start = Instant::now();
        let fw = check_windows(&probe).await;
        let took = start.elapsed();
        assert_eq!(fw.rule, RuleState::Unknown, "{fw:?}");
        // Without the total: about 8 s (netsh's own deadline) or more.
        assert!(took < Duration::from_secs(7), "{took:?}");

        // PowerShell used up the total: netsh is not started at all.
        let ran = dir.path().join("netsh-ran");
        let body = format!(
            "if ($args[0] -eq 'netsh') {{ New-Item -ItemType File -Path '{}' | Out-Null; exit 0 }}\n\
             Start-Sleep -Milliseconds 2500\n\
             'nestwork-host-fw rule=error public=1'",
            ran.display()
        );
        let probe = WindowsProbe {
            total: Duration::from_secs(3),
            ..shim(dir.path(), &body, WINDOWS_DEADLINE)
        };
        let fw = check_windows(&probe).await;
        assert_eq!(fw.rule, RuleState::Unknown, "{fw:?}");
        assert!(!ran.exists(), "netsh ran with under 1 s left");
    }

    #[tokio::test]
    async fn rule_error_with_the_firewall_off_skips_netsh() {
        let dir = tempfile::tempdir().unwrap();
        let body = "if ($args[0] -eq 'netsh') { exit 99 }\n\
                    'nestwork-host-fw rule=error public=0'";
        let fw = check_windows(&shim(dir.path(), body, WINDOWS_DEADLINE)).await;
        assert_eq!(
            fw,
            WindowsFirewall {
                rule: RuleState::Unknown,
                public_on: Some(false)
            }
        );
    }

    #[tokio::test]
    async fn powershell_missing_is_unknown() {
        let probe = WindowsProbe {
            powershell: Program::new(r"C:\nonexistent\powershell.exe", &["-Command", "x"]),
            netsh: Program::new(r"C:\nonexistent\netsh.exe", &[]),
            deadline: WINDOWS_DEADLINE,
            total: WINDOWS_TOTAL,
        };
        let fw = check_windows(&probe).await;
        assert_eq!(
            fw,
            WindowsFirewall {
                rule: RuleState::Unknown,
                public_on: None
            }
        );
        assert!(!hint(fw));
    }

    #[tokio::test]
    async fn hung_powershell_is_cut_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let probe = shim(
            dir.path(),
            "Start-Sleep -Seconds 60\n'nestwork-host-fw rule=missing public=1'",
            Duration::from_secs(3),
        );
        let start = Instant::now();
        let fw = check_windows(&probe).await;
        let took = start.elapsed();
        assert_eq!(fw.rule, RuleState::Unknown);
        assert!(!hint(fw));
        // Without the deadline this takes 60 s.
        assert!(took < Duration::from_secs(30), "{took:?}");
    }

    #[tokio::test]
    async fn garbage_or_endless_output_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        for body in [
            "'hello'",
            "while ($true) { 'nestwork-host-fw rule=missing public=1' }",
        ] {
            let fw = check_windows(&shim(dir.path(), body, Duration::from_secs(20))).await;
            assert_eq!(fw.rule, RuleState::Unknown, "{body}");
            assert!(!hint(fw));
        }
    }

    /// Longest a harness run may take; then it is killed and the test fails.
    const HARNESS_DEADLINE: Duration = Duration::from_secs(60);

    /// Runs `harness` (PowerShell) with the real PowerShell; its stdout.
    /// Killed (and the test failed) past [`HARNESS_DEADLINE`].
    fn run_harness(dir: &Path, harness: &str, args: &[&str]) -> String {
        use std::io::Read;
        use std::process::{Command, Stdio};
        let path = dir.join("harness.ps1");
        std::fs::write(&path, harness).unwrap();
        let mut child = Command::new(powershell())
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Read both pipes on their own threads, so a full pipe never blocks
        // the child; the threads end when the child ends or is killed.
        let read = |mut pipe: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        };
        let out = read(Box::new(child.stdout.take().unwrap()));
        let err = read(Box::new(child.stderr.take().unwrap()));
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > HARNESS_DEADLINE {
                let _ = child.kill();
                let _ = child.wait();
                panic!("PowerShell harness still running after {HARNESS_DEADLINE:?}; killed");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let stdout = String::from_utf8_lossy(&out.join().unwrap()).replace("\r\n", "\n");
        let stderr = String::from_utf8_lossy(&err.join().unwrap()).into_owned();
        assert!(status.success(), "{stdout}\n{stderr}");
        stdout
    }

    #[test]
    fn scripts_parse_in_powershell() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("add.ps1", WINDOWS_RULE_SCRIPT),
            ("remove.ps1", WINDOWS_RULE_REMOVE),
            ("check.ps1", WINDOWS_CHECK_SCRIPT),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let out = run_harness(
            dir.path(),
            "param($dir)\n\
             foreach ($f in 'add.ps1','remove.ps1','check.ps1') {\n\
               $errors = $null; $tokens = $null\n\
               [void][System.Management.Automation.Language.Parser]::ParseFile((Join-Path $dir $f), [ref]$tokens, [ref]$errors)\n\
               \"$f $($errors.Count)\"\n\
             }\n",
            &[&dir.path().to_string_lossy()],
        );
        assert_eq!(out, "add.ps1 0\nremove.ps1 0\ncheck.ps1 0\n");
    }

    /// Test functions in place of the firewall cmdlets (a function wins over
    /// a cmdlet of the same name); the harness refuses to run unless each
    /// name resolves to a function, so the real firewall is never touched.
    const SHADOWS: &str = r#"param($case, $script)
$calls = New-Object System.Collections.Generic.List[string]
function Get-NetFirewallRule {
  $calls.Add("get $args")
  switch ($case) {
    'none'    { }
    'ours'    { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'Nestwork'; Enabled = 1 } }
    'foreign' { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'Other'; Enabled = 1 } }
    'upper'   { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'NESTWORK'; Enabled = 1 } }
    'two'     { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'Nestwork' }; [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'Nestwork' } }
    'others'  { [pscustomobject]@{ Name = 'Something-Else'; Group = 'Nestwork' } }
  }
}
function Set-NetFirewallRule { foreach ($r in $input) { $calls.Add("set $($r.Group) $args") } }
function New-NetFirewallRule { $calls.Add("new $args") }
function Remove-NetFirewallRule { foreach ($r in $input) { $calls.Add("remove $($r.Group)") } }
foreach ($n in 'Get-NetFirewallRule','Set-NetFirewallRule','New-NetFirewallRule','Remove-NetFirewallRule') {
  if ((Get-Command $n).CommandType -ne 'Function') { Write-Output "NOT SHADOWED $n"; exit 3 }
}
$text = Get-Content -Raw -LiteralPath $script
try { & ([scriptblock]::Create($text)); 'ok' } catch { 'threw: ' + $_.Exception.Message }
$calls | ForEach-Object { $_ }
"#;

    fn run_shadowed(script: &str, case: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.ps1");
        std::fs::write(&path, script).unwrap();
        run_harness(dir.path(), SHADOWS, &[case, &path.to_string_lossy()])
    }

    #[test]
    fn add_script_creates_updates_and_refuses_a_foreign_rule() {
        // No rule: one New with every field, nothing else.
        let out = run_shadowed(WINDOWS_RULE_SCRIPT, "none");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "ok", "{out}");
        assert_eq!(lines[1], "get -PolicyStore PersistentStore", "{out}");
        assert_eq!(lines.len(), 3, "{out}");
        let new = lines[2];
        assert!(
            new.starts_with("new -Name Nestwork-Mesh-In -DisplayName "),
            "{new}"
        );
        for part in [
            "Nestwork: your machines over Rayfish",
            "-Group Nestwork",
            "-PolicyStore PersistentStore",
            "-Direction: Inbound",
            "-Action: Allow",
            "-Enabled: True",
            "-Profile: Any",
            "-Protocol: Any",
            "-LocalAddress: 200::/7",
            "-RemoteAddress: 200::/7",
            "-EdgeTraversalPolicy: Block",
        ] {
            assert!(new.contains(part), "{part} not in {new}");
        }
        // Other rules with other names do not count.
        let out = run_shadowed(WINDOWS_RULE_SCRIPT, "others");
        assert!(out.lines().nth(2).unwrap().starts_with("new "), "{out}");

        // Ours already there: updated in place, no second rule.
        let out = run_shadowed(WINDOWS_RULE_SCRIPT, "ours");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "ok", "{out}");
        assert_eq!(lines.len(), 3, "{out}");
        assert!(lines[2].starts_with("set Nestwork "), "{out}");
        assert!(lines[2].contains("-LocalAddress: 200::/7"), "{out}");

        // Another group owns the name, or two rules: stops, changes nothing.
        for (case, msg) in [
            (
                "foreign",
                "An unrelated firewall rule owns the Nestwork rule name.",
            ),
            // Group names differ by case only: not ours either.
            (
                "upper",
                "An unrelated firewall rule owns the Nestwork rule name.",
            ),
            ("two", "Multiple firewall rules own the Nestwork rule name."),
        ] {
            let out = run_shadowed(WINDOWS_RULE_SCRIPT, case);
            assert_eq!(
                out,
                format!("threw: {msg}\nget -PolicyStore PersistentStore\n"),
                "{case}"
            );
        }
    }

    #[test]
    fn remove_script_removes_only_ours() {
        let out = run_shadowed(WINDOWS_RULE_REMOVE, "ours");
        assert_eq!(
            out,
            "ok\nget -Name Nestwork-Mesh-In -PolicyStore PersistentStore -ErrorAction \
             SilentlyContinue\nremove Nestwork\n"
        );
        for case in ["foreign", "upper"] {
            let out = run_shadowed(WINDOWS_RULE_REMOVE, case);
            assert!(!out.contains("remove"), "{case}: {out}");
        }
        let out = run_shadowed(WINDOWS_RULE_REMOVE, "none");
        assert!(out.starts_with("ok\n") && !out.contains("remove"), "{out}");
    }

    /// The read-only check script itself, against test functions.
    const CHECK_SHADOWS: &str = r#"param($case, $script)
function Get-NetFirewallRule {
  switch ($case) {
    'present'  { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'Nestwork'; Enabled = 1 } }
    'disabled' { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'Nestwork'; Enabled = 2 } }
    'foreign'  { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'Other'; Enabled = 1 } }
    'upper'    { [pscustomobject]@{ Name = 'Nestwork-Mesh-In'; Group = 'NESTWORK'; Enabled = 1 } }
    'missing'  { Write-Error -Message 'x' -ErrorId 'CmdletizationQuery_NotFound_InstanceID' -Category ObjectNotFound }
    'denied'   { Write-Error -Message 'x' -ErrorId 'HRESULT 0x80041003' -Category PermissionDenied }
    'nocmd'    { Write-Error -Message 'x' -ErrorId 'CommandNotFoundException' -Category ObjectNotFound }
  }
}
function Get-NetFirewallProfile { if ($case -eq 'denied') { throw 'denied' }; [pscustomobject]@{ Enabled = 1 } }
function New-Object { throw 'no COM here' }
foreach ($n in 'Get-NetFirewallRule','Get-NetFirewallProfile','New-Object') {
  if ((Get-Command $n).CommandType -ne 'Function') { Write-Output "NOT SHADOWED $n"; exit 3 }
}
& ([scriptblock]::Create((Get-Content -Raw -LiteralPath $script)))
"#;

    #[test]
    fn check_script_answers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("check.ps1");
        std::fs::write(&path, WINDOWS_CHECK_SCRIPT).unwrap();
        for (case, want) in [
            ("present", "rule=present public=1"),
            ("disabled", "rule=disabled public=1"),
            ("foreign", "rule=other public=1"),
            ("upper", "rule=other public=1"),
            ("missing", "rule=missing public=1"),
            // Not the query's not-found: an error, not "missing".
            ("nocmd", "rule=error public=1"),
            ("denied", "rule=error public=-1"),
        ] {
            let out = run_harness(dir.path(), CHECK_SHADOWS, &[case, &path.to_string_lossy()]);
            assert_eq!(out, format!("nestwork-host-fw {want}\n"), "{case}");
        }
    }
}
