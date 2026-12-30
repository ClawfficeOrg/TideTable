//! Which `touches` entries overlap, so two agents are never sent into one file.

/// A comparable form of a `touches` entry, for comparing only, never for opening.
///
/// Forward slashes; `.`, `..`, `//` and a trailing `/` resolved; letter case folded, because
/// Windows and macOS open the same file under either case. The repo root is `.`.
pub fn norm_path(path: &str) -> String {
    let text = path.trim().replace('\\', "/");
    if text.is_empty() {
        return String::new();
    }
    // As posixpath.normpath, down to the two leading slashes POSIX gives a meaning of its own.
    let slashes = text.chars().take_while(|c| *c == '/').count();
    let root = match slashes {
        0 => "",
        2 => "//",
        _ => "/",
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            ".." if slashes > 0 => {} // nothing is above the root
            _ => parts.push(part),
        }
    }
    let joined = format!("{root}{}", parts.join("/"));
    if joined.is_empty() {
        return ".".into();
    }
    fold_case(&joined)
}

/// Close to Python's `str.casefold`: upper case first, so that `ß` meets `SS`.
fn fold_case(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c {
            // Its upper case is a plain `I`, but it is another letter than `i`.
            'ı' => vec![c],
            'ẞ' => vec!['s', 's'],
            _ => c.to_uppercase().flat_map(char::to_lowercase).collect(),
        })
        .collect()
}

/// True when one sequence can match both `a` and `b`, where a `star` stands for any run.
///
/// With `inside`, it is enough that one pattern runs out first: that is a directory
/// holding what the other names.
fn patterns_meet<T>(
    a: &[T],
    b: &[T],
    star: impl Fn(&T) -> bool,
    same: impl Fn(&T, &T) -> bool,
    inside: bool,
) -> bool {
    let mut meet = vec![vec![false; b.len() + 1]; a.len() + 1];
    for i in (0..=a.len()).rev() {
        for j in (0..=b.len()).rev() {
            meet[i][j] = match (a.get(i), b.get(j)) {
                (None, None) => true,
                (None, _) | (_, None) if inside => true,
                (Some(x), y) if star(x) => meet[i + 1][j] || y.is_some() && meet[i][j + 1],
                (x, Some(y)) if star(y) => meet[i][j + 1] || x.is_some() && meet[i + 1][j],
                (Some(x), Some(y)) => same(x, y) && meet[i + 1][j + 1],
                _ => false,
            };
        }
    }
    meet[0][0]
}

fn names_meet(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let same = |x: &char, y: &char| x == y || *x == '?' || *y == '?';
    patterns_meet(&a, &b, |c| *c == '*', same, false)
}

/// True when two owned paths overlap.
///
/// Equal paths conflict, and so does a directory against anything beneath it. `*`, `?` and
/// `**` are patterns, which conflict when some path could match both. `[` is an ordinary
/// character: web routes use it in file names. When in doubt the answer is true: waiting is
/// cheaper than a collision.
pub fn paths_conflict(a: &str, b: &str) -> bool {
    normed_conflict(&norm_path(a), &norm_path(b))
}

/// [`paths_conflict`] for paths that went through [`norm_path`] already.
pub(crate) fn normed_conflict(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let holds = |dir: &str, path: &str| {
        path.strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    if a == b || holds(a, b) || holds(b, a) {
        return true;
    }
    for (root, other) in [(a, b), (b, a)] {
        if root == "." {
            return other.split('/').next() != Some("..");
        }
        // A directory above the repo holds all of it.
        if root.split('/').all(|part| part == "..") {
            return true;
        }
    }
    if !a.contains(['*', '?']) && !b.contains(['*', '?']) {
        return false;
    }
    let (a, b): (Vec<&str>, Vec<&str>) = (a.split('/').collect(), b.split('/').collect());
    patterns_meet(&a, &b, |s| *s == "**", |x, y| names_meet(x, y), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_conflicts(expected: bool, pairs: &[(&str, &str)]) {
        for (a, b) in pairs {
            assert_eq!(paths_conflict(a, b), expected, "{a} ~ {b}");
            assert_eq!(paths_conflict(b, a), expected, "{b} ~ {a}");
        }
    }

    // The cases of DisjointTest in tests/test_cli.py.
    #[test]
    fn spellings_directories_and_the_root() {
        assert_conflicts(
            true,
            &[
                ("src\\auth.rs", "./src/auth.rs"),
                ("src/", "src/auth.rs"),
                ("src/Auth.rs", "SRC/auth.rs"),
                ("src/x/../auth.rs", "src//./auth.rs"),
                ("../lib/a.rs", "../LIB"),
                ("straße", "STRASSE"),
                ("straẞe", "strasse"),
                (".", "src/a.rs"),
                ("..", "src"),
                ("src/..", "a"),
            ],
        );
        assert_conflicts(
            false,
            &[
                ("src/auth.rs", "src/authz.rs"),
                ("", "src/auth.rs"),
                ("src/../docs", "src/a.rs"),
                ("../lib/a.rs", "lib/a.rs"),
                (".", "../lib/a.rs"),
                (".", ""),
            ],
        );
    }

    #[test]
    fn patterns_conflict_when_a_path_could_match_both() {
        assert_conflicts(
            true,
            &[
                ("src/*.rs", "src/auth.rs"),
                ("src/*.rs", "src"),
                ("src/*", "src/a/b.rs"),
                ("src/a*.rs", "src/*b.rs"),
                ("src/??.rs", "src/a*"),
                ("src/**/b.rs", "src/b.rs"),
                ("src/**/b.rs", "src/x/y/b.rs"),
                ("**/*.md", "docs/a.md"),
                ("p/[slug]/*.svelte", "p/[slug]/page.svelte"),
            ],
        );
        assert_conflicts(
            false,
            &[
                ("src/*.rs", "src/auth.py"),
                ("src/a*.rs", "src/b*.rs"),
                ("src/?.rs", "src/ab.rs"),
                ("src/**/b.rs", "docs/b.rs"),
                ("p/[slug]/*.svelte", "p/s/page.svelte"),
            ],
        );
    }
}
