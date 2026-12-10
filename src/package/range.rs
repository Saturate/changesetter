//! Version ranges as Cargo, npm and Helm write them, as far as deciding
//! whether a new version still matches and rewriting a range to the new
//! version needs.

use std::cmp::Ordering;

use crate::changeset::types::BumpLevel;
use crate::package::types::Version;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// A bare `1.2.3` means `^1.2.3`; comparators are joined with commas.
    Cargo,
    /// A bare `1.2.3` means `=1.2.3`; comparators are joined with spaces,
    /// alternatives with `||`. Helm's constraints read the same way.
    Npm,
}

/// Whether `range` admits `version`, or `None` when the range isn't one this
/// module understands (a git URL, a dist-tag, `npm:` aliases).
pub fn satisfies(version: &Version, range: &str, flavor: Flavor) -> Option<bool> {
    let alternatives: Vec<&str> = match flavor {
        Flavor::Cargo => vec![range],
        Flavor::Npm => range.split("||").collect(),
    };
    let mut any = false;
    for alternative in alternatives {
        let set = comparator_set(alternative, flavor)?;
        any |= set_matches(&set, version);
    }
    Some(any)
}

/// Whether `range` takes any version, which leaves nothing to keep current.
pub fn is_any(range: &str) -> bool {
    matches!(range.trim(), "" | "*" | "x" | "X")
}

/// `range` moved to `version` with its operator kept: `^1.0.0` becomes
/// `^2.0.0`, `=1.0.0` becomes `=2.0.0`, a bare `1.0` becomes `2.0.0`. A
/// bounded range moves its lower bound to `version` and keeps its upper
/// bound while that still admits `version`, or else puts it one `bump`
/// above, as changesets does: `>=1.0.0 <2.0.0` and a major to 2.0.0 give
/// `>=2.0.0 <3.0.0`. `None` for alternatives, wildcards, a lone upper bound
/// and other ranges only a person can move without changing what they mean.
pub fn rewrite(range: &str, version: &Version, bump: BumpLevel, flavor: Flavor) -> Option<String> {
    let range = range.trim();
    let tokens: Vec<String> = match flavor {
        Flavor::Cargo => range.split(',').map(|t| t.trim().to_string()).collect(),
        Flavor::Npm if range.contains("||") || range.contains(" - ") => return None,
        Flavor::Npm => join_ops(range.split([' ', ',']).filter(|t| !t.is_empty())),
    };
    match tokens.as_slice() {
        [single] => {
            let (op, rest) = split_op(single);
            if partial(rest)?.wildcard {
                return None;
            }
            let op = match op {
                "" | "^" | "~" | "=" | ">=" => op,
                ">" => ">=",
                _ => return None,
            };
            Some(format!("{op}{version}"))
        }
        [first, second] => {
            let is_lower = |t: &str| t.starts_with('>');
            let is_upper = |t: &str| t.starts_with('<');
            let (lower_first, upper) = if is_lower(first) && is_upper(second) {
                (true, second)
            } else if is_upper(first) && is_lower(second) {
                (false, first)
            } else {
                return None;
            };
            for token in [first, second] {
                let (_, rest) = split_op(token);
                if partial(rest)?.wildcard {
                    return None;
                }
            }
            // The stable release, not the pre-release: `<2.0.0` doesn't admit
            // `1.1.0-beta.0` under the pre-release rule, and a bound computed
            // from `2.0.0-beta.0` would be `<2.0.0`, which the exit release
            // then narrows to one patch.
            let stable = Version {
                pre: None,
                ..version.clone()
            };
            let upper =
                if comparator_set(upper, flavor).is_some_and(|set| set_matches(&set, &stable)) {
                    upper.clone()
                } else {
                    let next = match bump {
                        BumpLevel::Major => stable.bump_major(),
                        BumpLevel::Minor => stable.bump_minor(),
                        _ => stable.bump_patch(),
                    };
                    format!("<{next}")
                };
            let lower = format!(">={version}");
            let separator = match flavor {
                Flavor::Cargo => ", ",
                Flavor::Npm => " ",
            };
            Some(if lower_first {
                format!("{lower}{separator}{upper}")
            } else {
                format!("{upper}{separator}{lower}")
            })
        }
        _ => None,
    }
}

/// Semver precedence, build metadata aside.
pub fn compare(a: &Version, b: &Version) -> Ordering {
    (a.major, a.minor, a.patch)
        .cmp(&(b.major, b.minor, b.patch))
        .then_with(|| match (&a.pre, &b.pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => compare_pre(x, y),
        })
}

fn compare_pre(a: &str, b: &str) -> Ordering {
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Gte,
    Gt,
    Lt,
    Lte,
    Eq,
}

#[derive(Debug, Clone)]
struct Comparator {
    op: Op,
    version: Version,
}

/// A version as written in a range: missing or wildcard parts are `None`.
#[derive(Debug, Clone)]
struct Partial {
    major: Option<u64>,
    minor: Option<u64>,
    patch: Option<u64>,
    pre: Option<String>,
    wildcard: bool,
}

impl Partial {
    fn floor(&self) -> Version {
        Version {
            major: self.major.unwrap_or(0),
            minor: self.minor.unwrap_or(0),
            patch: self.patch.unwrap_or(0),
            pre: self.pre.clone(),
        }
    }
}

fn split_op(s: &str) -> (&str, &str) {
    for op in [">=", "<=", "^", "~", "=", ">", "<"] {
        if let Some(rest) = s.strip_prefix(op) {
            return (op, rest.trim_start());
        }
    }
    ("", s)
}

fn partial(s: &str) -> Option<Partial> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let s = s.split_once('+').map_or(s, |(v, _)| v);
    let (core, pre) = match s.split_once('-') {
        Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_string())),
        Some(_) => return None,
        None => (s, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if core.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut nums = [None; 3];
    let mut wildcard = false;
    for (slot, part) in nums.iter_mut().zip(&parts) {
        if matches!(*part, "*" | "x" | "X") {
            wildcard = true;
        } else if !wildcard {
            *slot = Some(part.parse().ok()?);
        }
    }
    Some(Partial {
        major: nums[0],
        minor: nums[1],
        patch: nums[2],
        pre,
        wildcard,
    })
}

fn comparator_set(range: &str, flavor: Flavor) -> Option<Vec<Comparator>> {
    let range = range.trim();
    if is_any(range) {
        return Some(vec![Comparator {
            op: Op::Gte,
            version: Version::new(0, 0, 0),
        }]);
    }
    if flavor == Flavor::Npm
        && let Some((low, high)) = range.split_once(" - ")
    {
        let low = partial(low)?;
        let high = partial(high)?;
        let mut set = vec![Comparator {
            op: Op::Gte,
            version: low.floor(),
        }];
        set.extend(upper_of(&high, true));
        return Some(set);
    }
    let tokens: Vec<String> = match flavor {
        Flavor::Cargo => range.split(',').map(|t| t.trim().to_string()).collect(),
        Flavor::Npm => join_ops(range.split([' ', ',']).filter(|t| !t.is_empty())),
    };
    let mut set = Vec::new();
    for token in tokens {
        set.extend(desugar(&token, flavor)?);
    }
    Some(set)
}

/// `>= 1.0.0` written with a space is one comparator, not two tokens.
fn join_ops<'a>(tokens: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut pending = String::new();
    for token in tokens {
        if matches!(token, ">=" | "<=" | ">" | "<" | "=" | "^" | "~") {
            pending.push_str(token);
            continue;
        }
        out.push(format!("{pending}{token}"));
        pending.clear();
    }
    out
}

fn desugar(token: &str, flavor: Flavor) -> Option<Vec<Comparator>> {
    let (op, rest) = split_op(token);
    let p = partial(rest)?;
    let floor = p.floor();
    let gte = |v: Version| Comparator {
        op: Op::Gte,
        version: v,
    };
    let lt = |v: Version| Comparator {
        op: Op::Lt,
        version: v,
    };
    let op = match (op, flavor) {
        ("", Flavor::Cargo) if !p.wildcard => "^",
        ("", _) => "=",
        (op, _) => op,
    };
    let nothing = || vec![lt(Version::new(0, 0, 0))];
    Some(match op {
        "^" => {
            let upper = match (p.major, p.minor, p.patch) {
                (Some(0), Some(0), Some(patch)) => Version::new(0, 0, patch + 1),
                (Some(0), Some(minor), _) => Version::new(0, minor + 1, 0),
                (Some(major), _, _) => Version::new(major + 1, 0, 0),
                (None, _, _) => return Some(vec![gte(Version::new(0, 0, 0))]),
            };
            vec![gte(floor), lt(upper)]
        }
        "~" => {
            let upper = match (p.major, p.minor) {
                (Some(major), Some(minor)) => Version::new(major, minor + 1, 0),
                (Some(major), None) => Version::new(major + 1, 0, 0),
                (None, _) => return Some(vec![gte(Version::new(0, 0, 0))]),
            };
            vec![gte(floor), lt(upper)]
        }
        "=" => {
            if p.patch.is_some() && p.minor.is_some() && p.major.is_some() {
                vec![Comparator {
                    op: Op::Eq,
                    version: floor,
                }]
            } else {
                let mut set = vec![gte(floor)];
                set.extend(upper_of(&p, false));
                set
            }
        }
        ">=" => vec![gte(floor)],
        ">" | "<" if p.major.is_none() => nothing(),
        ">" => match (p.major, p.minor, p.patch) {
            (Some(_), Some(_), Some(_)) => vec![Comparator {
                op: Op::Gt,
                version: floor,
            }],
            _ => upper_of(&p, false)
                .into_iter()
                .map(|c| gte(c.version))
                .collect(),
        },
        "<" => vec![lt(floor)],
        "<=" => match (p.major, p.minor, p.patch) {
            (Some(_), Some(_), Some(_)) => vec![Comparator {
                op: Op::Lte,
                version: floor,
            }],
            _ => upper_of(&p, false),
        },
        _ => return None,
    })
}

/// The exclusive upper bound a partial version implies: `1.2` stops before
/// `1.3.0`, `1` before `2.0.0`. A full version is its own bound, included
/// when `inclusive`.
fn upper_of(p: &Partial, inclusive: bool) -> Vec<Comparator> {
    match (p.major, p.minor, p.patch) {
        (Some(major), Some(minor), Some(patch)) => vec![Comparator {
            op: if inclusive { Op::Lte } else { Op::Lt },
            version: Version {
                pre: p.pre.clone(),
                ..Version::new(major, minor, patch)
            },
        }],
        (Some(major), Some(minor), None) => vec![Comparator {
            op: Op::Lt,
            version: Version::new(major, minor + 1, 0),
        }],
        (Some(major), None, _) => vec![Comparator {
            op: Op::Lt,
            version: Version::new(major + 1, 0, 0),
        }],
        (None, _, _) => vec![],
    }
}

fn set_matches(set: &[Comparator], version: &Version) -> bool {
    let each = set.iter().all(|c| {
        let order = compare(version, &c.version);
        match c.op {
            Op::Gte => order != Ordering::Less,
            Op::Gt => order == Ordering::Greater,
            Op::Lt => order == Ordering::Less,
            Op::Lte => order != Ordering::Greater,
            Op::Eq => order == Ordering::Equal,
        }
    });
    if !each {
        return false;
    }
    // A pre-release only matches a range that names a pre-release of the
    // same version, in npm, Cargo and Helm alike.
    match &version.pre {
        None => true,
        Some(_) => set.iter().any(|c| {
            c.version.pre.is_some()
                && (c.version.major, c.version.minor, c.version.patch)
                    == (version.major, version.minor, version.patch)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn npm(version: &str, range: &str) -> bool {
        satisfies(&v(version), range, Flavor::Npm).unwrap()
    }

    fn cargo(version: &str, range: &str) -> bool {
        satisfies(&v(version), range, Flavor::Cargo).unwrap()
    }

    #[test]
    fn caret_follows_the_leftmost_non_zero_part() {
        assert!(npm("1.9.0", "^1.0.0"));
        assert!(!npm("2.0.0", "^1.0.0"));
        assert!(npm("0.1.9", "^0.1.0"));
        assert!(!npm("0.2.0", "^0.1.0"));
        assert!(!npm("0.0.2", "^0.0.1"));
        assert!(npm("1.5.0", "^1"));
        assert!(!npm("0.9.0", "^1.0.0"));
    }

    #[test]
    fn bare_version_is_caret_in_cargo_and_exact_in_npm() {
        assert!(cargo("1.2.0", "1.0.0"));
        assert!(!npm("1.2.0", "1.0.0"));
        assert!(npm("1.0.0", "1.0.0"));
        assert!(cargo("0.1.5", "0.1"));
        assert!(!cargo("0.2.0", "0.1"));
    }

    #[test]
    fn cargo_wildcard_is_an_x_range_not_a_caret() {
        assert!(cargo("1.2.5", "1.2.*"));
        assert!(!cargo("1.3.0", "1.2.*"));
        assert!(cargo("1.9.0", "1.*"));
        assert!(!cargo("2.0.0", "1.*"));
        assert!(cargo("0.9.0", "0.*"));
        assert!(!cargo("0.2.0", "0.1.*"));
    }

    #[test]
    fn greater_or_less_than_any_matches_nothing() {
        assert!(!npm("1.2.0", ">*"));
        assert!(!npm("1.2.0", "<*"));
        assert!(npm("1.2.0", ">=*"));
    }

    #[test]
    fn tilde_exact_and_comparators() {
        assert!(cargo("1.0.9", "~1.0"));
        assert!(!cargo("1.1.0", "~1.0"));
        assert!(!cargo("1.0.1", "=1.0.0"));
        assert!(cargo("2.5.0", ">=1.0.0, <3.0.0"));
        assert!(!cargo("3.0.0", ">=1.0.0, <3.0.0"));
        assert!(npm("2.5.0", ">=1.0.0 <3.0.0"));
        assert!(npm("2.5.0", ">= 1.0.0 < 3.0.0"));
        assert!(npm("2.0.0", "^1.0.0 || ^2.0.0"));
        assert!(npm("1.4.0", "1.x"));
        assert!(!npm("2.0.0", "1.x"));
        assert!(npm("2.3.0", "1.0.0 - 2.3"));
        assert!(!npm("2.4.0", "1.0.0 - 2.3"));
        assert!(npm("1.0.0", "*"));
    }

    #[test]
    fn pre_release_only_matches_a_range_naming_one_of_its_version() {
        assert!(!npm("1.0.1-beta.0", "^1.0.0"));
        assert!(!cargo("1.0.1-beta.0", "1.0.0"));
        assert!(npm("1.0.1-beta.1", "^1.0.1-beta.0"));
        assert!(!npm("1.0.2-beta.0", "^1.0.1-beta.0"));
        assert!(npm("1.0.2", "^1.0.1-beta.0"));
        assert!(!npm("2.0.0-rc.0", "^1.0.0"));
    }

    #[test]
    fn unparseable_ranges_are_unknown() {
        assert_eq!(satisfies(&v("1.0.0"), "github:o/r", Flavor::Npm), None);
        assert_eq!(satisfies(&v("1.0.0"), "latest", Flavor::Npm), None);
        assert_eq!(satisfies(&v("1.0.0"), "1.0.0.0", Flavor::Npm), None);
    }

    #[test]
    fn rewrite_keeps_the_operator() {
        let new = v("2.0.0");
        let r = |range: &str| rewrite(range, &new, BumpLevel::Major, Flavor::Npm);
        assert_eq!(r("^1.0.0").as_deref(), Some("^2.0.0"));
        assert_eq!(r("~1.0").as_deref(), Some("~2.0.0"));
        assert_eq!(r("=1.0.0").as_deref(), Some("=2.0.0"));
        assert_eq!(r("1.0.0").as_deref(), Some("2.0.0"));
        assert_eq!(r(">=1.0.0").as_deref(), Some(">=2.0.0"));
        assert_eq!(r(">1.0.0").as_deref(), Some(">=2.0.0"));
        assert_eq!(r("<2.0.0"), None);
        assert_eq!(r("1.x"), None);
        assert_eq!(r("^1 || ^2"), None);
        assert_eq!(
            rewrite("^1.0.0", &v("1.0.1-beta.0"), BumpLevel::Patch, Flavor::Npm).as_deref(),
            Some("^1.0.1-beta.0")
        );
    }

    #[test]
    fn rewrite_keeps_an_upper_bound_the_stable_release_still_meets() {
        let r =
            |range: &str, version: &str, bump, flavor| rewrite(range, &v(version), bump, flavor);
        assert_eq!(
            r(
                ">=1.0.0 <2.0.0",
                "1.1.0-beta.0",
                BumpLevel::Minor,
                Flavor::Npm
            )
            .as_deref(),
            Some(">=1.1.0-beta.0 <2.0.0")
        );
        assert_eq!(
            r(
                ">=1.0.0, <2.0.0",
                "1.1.0-beta.0",
                BumpLevel::Minor,
                Flavor::Cargo
            )
            .as_deref(),
            Some(">=1.1.0-beta.0, <2.0.0")
        );
        assert_eq!(
            r(
                ">=1.0.0 <2.0.0",
                "2.0.0-beta.0",
                BumpLevel::Major,
                Flavor::Npm
            )
            .as_deref(),
            Some(">=2.0.0-beta.0 <3.0.0")
        );
        assert_eq!(
            r(
                ">=1.0.0 <1.1.0",
                "1.1.0-beta.0",
                BumpLevel::Minor,
                Flavor::Npm
            )
            .as_deref(),
            Some(">=1.1.0-beta.0 <1.2.0")
        );
    }

    #[test]
    fn rewrite_moves_both_bounds_of_a_bounded_range() {
        let r =
            |range: &str, version: &str, bump, flavor| rewrite(range, &v(version), bump, flavor);
        assert_eq!(
            r(">=0.1.0, <0.2.0", "0.2.0", BumpLevel::Minor, Flavor::Cargo).as_deref(),
            Some(">=0.2.0, <0.3.0")
        );
        assert_eq!(
            r(">=1.0.0 <3.0.0", "2.0.0", BumpLevel::Major, Flavor::Npm).as_deref(),
            Some(">=2.0.0 <3.0.0")
        );
        assert_eq!(
            r(">=1.0.0 <=2.0.0", "2.0.0", BumpLevel::Major, Flavor::Npm).as_deref(),
            Some(">=2.0.0 <=2.0.0")
        );
        assert_eq!(
            r(">=1.0.0 <2.0.0", "2.0.0", BumpLevel::Major, Flavor::Npm).as_deref(),
            Some(">=2.0.0 <3.0.0")
        );
        assert_eq!(
            r(
                ">=1.0.0 <2.0.0 || ^3",
                "2.0.0",
                BumpLevel::Major,
                Flavor::Npm
            ),
            None
        );
    }

    #[test]
    fn compare_orders_pre_releases_before_their_release() {
        assert_eq!(
            compare(&v("1.0.0-beta.2"), &v("1.0.0-beta.10")),
            Ordering::Less
        );
        assert_eq!(
            compare(&v("1.0.0-beta"), &v("1.0.0-beta.1")),
            Ordering::Less
        );
        assert_eq!(compare(&v("1.0.0-alpha"), &v("1.0.0-beta")), Ordering::Less);
        assert_eq!(compare(&v("1.0.0-rc.1"), &v("1.0.0")), Ordering::Less);
    }
}
