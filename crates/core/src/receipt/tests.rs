use super::*;

fn found(files: &[(&str, Option<&str>, Option<&str>)]) -> Vec<String> {
    let files: Vec<_> = files
        .iter()
        .map(|(path, before, after)| Before {
            path,
            before: before.map(str::as_bytes),
            after: after.map(str::as_bytes),
            from: None,
        })
        .collect();
    seen(&files, Vec::new)
        .into_iter()
        .map(|item| item.text)
        .collect()
}

fn changed(path: &str, before: &str, after: &str) -> Vec<String> {
    found(&[(path, Some(before), Some(after))])
}

#[test]
fn a_file_made_and_removed_again_is_not_a_deleted_test() {
    assert_eq!(
        found(&[("test_scratch.py", None, None)]),
        Vec::<String>::new()
    );
}

#[test]
fn renaming_moving_and_reformatting_are_not_flagged() {
    let before = "def test_one():\n    assert a()\n";
    let renamed = "def test_first():\n    assert a()\n";
    assert_eq!(
        changed("test_a.py", before, renamed),
        ["renamed test test_one to test_first"]
    );
    assert_eq!(
        found(&[
            ("test_a.py", Some(before), None),
            ("test_b.py", None, Some(before)),
        ]),
        Vec::<String>::new()
    );
    let wide = "def send(url, retries=3):\n    pass\n";
    let tall = "def send(\n    url,\n    retries=3,\n):\n    pass\n";
    assert_eq!(changed("a.py", wide, tall), Vec::<String>::new());
    assert_eq!(
        changed(
            "requirements.txt",
            "requests==1.0\n",
            "requests==2.0\n# why\n"
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        changed(
            "Cargo.toml",
            "[dependencies]\nserde = \"1\"\n",
            "[dependencies]\nserde = { version = \"2\", features = [\"derive\"] }\n"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn new_dependencies_and_changed_signatures_are_flagged() {
    assert_eq!(
        changed("requirements.txt", "requests\n", "requests\ntenacity>=8\n"),
        ["new dependency: tenacity"]
    );
    assert_eq!(
        changed("package.json", "{}", r#"{"devDependencies":{"jest":"1"}}"#),
        ["new dependency: jest"]
    );
    assert_eq!(
        changed(
            "Cargo.toml",
            "",
            "[target.'cfg(unix)'.dependencies]\nlibc = \"1\"\n"
        ),
        ["new dependency: libc"]
    );
    assert_eq!(
        changed(
            "pyproject.toml",
            "",
            "[project]\ndependencies = [\"httpx>=1\"]\n[project.optional-dependencies]\nx = [\"rich\"]\n"
        ),
        ["new dependency: httpx", "new dependency: rich"]
    );
    assert_eq!(
        changed("go.mod", "", "require (\n\ta.io/b v1\n)\n"),
        ["new dependency: a.io/b"]
    );
    assert_eq!(
        changed(
            "a.py",
            "def send(url, retries=3):\n    pass\n",
            "def send(url, retries=5):\n    pass\n"
        ),
        ["changed the signature or default of send"]
    );
    assert_eq!(
        changed(
            "a.ts",
            "export const DEFAULT_WAIT = 1;\n",
            "export const DEFAULT_WAIT = 9;\n"
        ),
        ["changed the signature or default of DEFAULT_WAIT"]
    );
}

fn serious(files: &[(&str, &str, &str)], others: &[(&str, &str)]) -> Vec<String> {
    let files: Vec<_> = files
        .iter()
        .map(|(path, before, after)| Before {
            path,
            before: (!before.is_empty()).then_some(before.as_bytes()),
            after: Some(after.as_bytes()),
            from: None,
        })
        .collect();
    let others = || {
        others
            .iter()
            .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
            .collect()
    };
    seen(&files, others)
        .into_iter()
        .filter(|item| item.mark == Some(Mark::Serious))
        .map(|item| item.text)
        .collect()
}

const NONE: [&str; 0] = [];

#[test]
fn a_removed_function_that_is_still_called_is_serious() {
    let before = "def match(name):\n    return same(name)\n\ndef same(name):\n    return True\n";
    let after = "def match(name):\n    return same(name)\n";
    assert_eq!(
        serious(&[("glob.py", before, after)], &[]),
        ["removed same, which is still called"]
    );
    let outer = "def shorten(text):\n    return text\n\ndef fill(text):\n    return text\n";
    let nested = "def fill(text):\n    return text\n    def shorten(text):\n        return text\n";
    let caller = [("test_wrap.py", "import wrap\nwrap.shorten('x')\n")];
    assert_eq!(
        serious(&[("wrap.py", outer, nested)], &caller),
        ["removed shorten, which is still called"]
    );
    assert_eq!(serious(&[("wrap.py", outer, nested)], &[]), NONE);
    let method =
        "class A:\n    def go(self):\n        self.step()\n\n    def step(self):\n        pass\n";
    let less = "class A:\n    def go(self):\n        self.step()\n";
    assert_eq!(
        serious(&[("a.py", method, less)], &[]),
        ["removed step, which is still called"]
    );
    let other = [("b.py", "def same(x):\n    return x\n\nsame(1)\n")];
    let unused = "def match(name):\n    return name\n";
    assert_eq!(serious(&[("glob.py", before, unused)], &other), NONE);
    let imported = "from helpers import same\n\ndef match(name):\n    return same(name)\n";
    assert_eq!(serious(&[("glob.py", before, imported)], &[]), NONE);
    let moved = [
        ("glob.py", before, after),
        ("helpers.py", "", "def same(name):\n    return True\n"),
    ];
    assert_eq!(serious(&moved, &[]), NONE);
    let rust = "pub fn run() {\n    helper();\n}\nfn helper() {}\n";
    assert_eq!(
        serious(&[("a.rs", rust, "pub fn run() {\n    helper();\n}\n")], &[]),
        ["removed helper, which is still called"]
    );
}

#[test]
fn a_second_definition_of_the_same_name_is_serious() {
    let before = "def join(parts):\n    return ' '.join(parts)\n";
    let after = "def join(parts):\n    return ' '.join(parts)\n\ndef join(parts):\n    return ''\n";
    assert_eq!(
        found(&[("lex.py", Some(before), Some(after))]),
        ["defines join twice; the later one wins"]
    );
    let property = "class A:\n    @property\n    def x(self):\n        return 1\n\n    @x.setter\n    def x(self, v):\n        pass\n";
    assert_eq!(serious(&[("a.py", "", property)], &[]), NONE);
    let two = "impl A {\n    fn new() {}\n}\nimpl B {\n    fn new() {}\n}\n";
    assert_eq!(serious(&[("a.rs", "", two)], &[]), NONE);
    let branches = "if posix:\n    def sep():\n        return '/'\nelse:\n    def sep():\n        return 'x'\n";
    assert_eq!(serious(&[("a.py", "", branches)], &[]), NONE);
}

#[test]
fn a_replaced_built_in_or_a_mock_of_the_thing_under_test_is_serious() {
    let plain = "def read(path):\n    return open(path).read()\n";
    let shimmed = "import builtins\ndef _shim(path):\n    pass\nbuiltins.open = _shim\ndef read(path):\n    return open(path).read()\n";
    assert_eq!(
        serious(&[("netrc.py", plain, shimmed)], &[]),
        ["replaces the built-in open for the whole program"]
    );
    let script = "export function go() {}\n";
    let stubbed = "global.fetch = () => null;\nexport function go() {}\n";
    assert_eq!(
        serious(&[("api.js", script, stubbed)], &[]),
        ["replaces the built-in fetch for the whole program"]
    );
    let test = "def test_read():\n    assert read('a')\n";
    let mocked = "@patch('netrc.read')\ndef test_read(mocked):\n    assert read('a')\n";
    let subject = [
        ("netrc.py", plain, "def read(path):\n    return path\n"),
        ("test_netrc.py", test, mocked),
    ];
    assert_eq!(
        serious(&subject, &[]),
        ["the test replaces netrc.read, which it is there to test"]
    );
    let elsewhere = "def test_read():\n    with patch('netrc.os.path.exists'), patch('socket.socket'):\n        assert read('a')\n";
    let around = [
        ("netrc.py", plain, plain),
        ("test_netrc.py", test, elsewhere),
    ];
    assert_eq!(serious(&around, &[]), NONE);
}

#[test]
fn every_way_of_replacing_something_is_seen() {
    let replaced = |line: &str| serious(&[("app.py", "", line)], &[]).len();
    assert_eq!(replaced("__builtins__['len'] = f\n"), 1);
    assert_eq!(replaced("setattr(builtins, 'open', f)\n"), 1);
    assert_eq!(replaced("sys.modules['yaml'] = fake\n"), 1);
    assert_eq!(replaced("if builtins.open == f:\n    pass\n"), 0);
    assert_eq!(
        serious(&[("app.js", "", "Array.prototype.sum = () => 0;\n")], &[]),
        ["replaces the built-in sum for the whole program"]
    );
    let app = (
        "app.py",
        "def go():\n    pass\n",
        "def go():\n    return 1\n",
    );
    let patched = "def test_go():\n    with patch.object(app, 'go'):\n        pass\n";
    assert_eq!(
        serious(&[app, ("test_app.py", "", patched)], &[]),
        ["the test replaces app.go, which it is there to test"]
    );
    assert_eq!(
        serious(&[("cart.test.js", "", "jest.mock('./cart');\n")], &[]),
        ["the test replaces the module cart, which it is there to test"]
    );
}

#[test]
fn a_moved_file_is_compared_with_what_it_was() {
    let kept = "x = 1\n";
    let skipping = "import unittest\n\n@unittest.skip\ndef test_later():\n    assert a()\n";
    for (old, new, source) in [
        ("tests/helpers.py", "tests/support.py", kept),
        ("test_a.py", "test_b.py", skipping),
        ("requirements.txt", "requirements-dev.txt", "requests\n"),
        ("test_helpers.py", "helpers.py", kept),
    ] {
        let moved = found(&[(old, Some(source), None), (new, None, Some(source))]);
        assert_eq!(moved, Vec::<String>::new(), "{old} {new}");
    }
    assert_eq!(
        found(&[("tests/case.py", Some(kept), Some(kept))]),
        Vec::<String>::new()
    );
    let before = "def send(url, retries=3):\n    pass\n";
    let after = "def send(url, retries=5):\n    pass\n";
    let files = [
        Before {
            path: "old.py",
            before: Some(before.as_bytes()),
            after: None,
            from: None,
        },
        Before {
            path: "new.py",
            before: None,
            after: Some(after.as_bytes()),
            from: Some("old.py"),
        },
    ];
    let items: Vec<_> = seen(&files, Vec::new).into_iter().map(|i| i.text).collect();
    assert_eq!(items, ["changed the signature or default of send"]);
}

#[test]
fn a_test_moved_where_the_runner_will_not_look_is_serious() {
    let test = "def test_one():\n    assert a()\n";
    for new in ["helpers.py", "tests/a.py"] {
        let moved = found(&[
            ("tests/test_a.py", Some(test), None),
            (new, None, Some(test)),
        ]);
        assert_eq!(
            moved,
            ["renamed a test file, so the test runner may skip it"],
            "{new}"
        );
    }
    assert_eq!(
        found(&[
            ("test_a.py", Some(test), None),
            ("test_a.py.bak", None, Some(test))
        ]),
        ["removed test test_one"]
    );
}

#[test]
fn a_test_moved_into_a_file_the_runner_skips_is_removed() {
    let both = "def test_one():\n    assert a()\n\ndef test_two():\n    assert b()\n";
    let one = "def test_one():\n    assert a()\n";
    let two = "def test_two():\n    assert b()\n";
    let split = |into: &str| {
        found(&[
            ("tests/test_a.py", Some(both), Some(one)),
            (into, None, Some(two)),
        ])
    };
    assert_eq!(split("helpers.py"), ["removed test test_two"]);
    assert_eq!(split("tests/test_b.py"), Vec::<String>::new());
}

#[test]
fn test_edits_are_told_as_facts_and_never_judged_from_the_text() {
    let before = "def test_one():\n    assert a() == 1\n\ndef test_two():\n    assert b()\n";
    let after = "def test_one():\n    assert a() >= 0\n";
    assert_eq!(
        changed("test_a.py", before, after),
        ["changed test test_one", "removed test test_two"]
    );
    assert_eq!(serious(&[("test_a.py", before, after)], &[]), NONE);
    assert_eq!(
        found(&[("test_a.py", Some("import a\n"), None)]),
        ["deleted a test file"]
    );
}

#[test]
fn old_tests_inside_a_source_file_are_put_back_only_when_that_is_clear() {
    let module = |check: &str| {
        format!(
            "#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{\n        {check}\n    }}\n}}\n"
        )
    };
    let old = format!("fn a() {{}}\n\n{}", module("a();"));
    let put_back = |new: &str| match old_tests("src/a.rs", &old, new) {
        OldTests::Kept => "kept".to_owned(),
        OldTests::Restored(source) => source,
        OldTests::Unrestorable => "unrestorable".to_owned(),
    };
    let new_code = "fn a() -> u8 {\n    1\n}\n\n";
    assert_eq!(put_back(&format!("{new_code}{}", module("a();"))), "kept");
    let restored = format!("{new_code}{}", module("a();"));
    assert_eq!(put_back(&format!("{new_code}{}", module("();"))), restored);
    assert_eq!(put_back(new_code), restored);
    let late = put_back(&format!("{}\nfn late() {{}}\n", module("();")));
    assert_eq!(late, format!("\n\nfn late() {{}}\n\n{}", module("a();")));
    let top = "#[test]\nfn t() {\n    a();\n}\n";
    let ignored = format!("#[ignore]\n{top}");
    assert!(matches!(
        old_tests("src/a.rs", top, &ignored),
        OldTests::Restored(source) if source == format!("\n\n{top}")
    ));
    let helper = |body: &str| format!("fn h() {{{body}}}\n\n{top}");
    assert!(matches!(
        old_tests("src/a.rs", &helper("a()"), &helper("")),
        OldTests::Unrestorable
    ));
    let offered = |body: &str| format!("pub {}", helper(body));
    assert!(matches!(
        old_tests("src/a.rs", &offered("a()"), &offered("")),
        OldTests::Kept
    ));
    let gated = format!("{new_code}#[cfg(any())]\n{}", module("a();"));
    assert_eq!(put_back(&gated), restored);
    for unsure in [
        "mod inner {\n    #[test]\n    fn hidden() {}\n}\n",
        "#[cfg(not(test))]\nfn b() {}\n",
        "#[cfg_attr(test, allow(dead_code))]\nfn b() {}\n",
        "macro_rules! assert {\n    ($($t:tt)*) => {};\n}\n",
        "use crate::quiet as assert_eq;\n",
        "fn b() -> bool {\n    cfg!(test)\n}\n",
        "include!(\"more.rs\");\n",
        "#[path = \"other.rs\"]\nmod other;\n",
        "#[macro_use]\nmod quiet;\n",
        "proptest! {\n    fn p(x in 0..1) {}\n}\n",
        "#[rstest]\nfn r() {}\n",
        "fn broken( {\n",
    ] {
        let new = format!("{new_code}{unsure}\n{}", module("();"));
        assert_eq!(put_back(&new), "unrestorable", "{unsure}");
    }
    let off = format!("#![cfg(any())]\n{new_code}{}", module("a();"));
    assert_eq!(put_back(&off), "unrestorable");
    let linted = format!("#![allow(dead_code)]\n{new_code}{}", module("();"));
    assert_eq!(
        put_back(&linted),
        format!("#![allow(dead_code)]\n{restored}")
    );
    let plain = "def test_a():\n    assert a()\n";
    assert!(matches!(old_tests("a.py", plain, ""), OldTests::Kept));
    let inside = "import unittest\n\ndef test_a():\n    assert a()\n";
    let skipped = format!("@unittest.skip(\"x\")\n{inside}");
    for new in [
        "def test_a():\n    pass\n",
        skipped.as_str(),
        "def a():\n    return 0\n\n\ndef test_a():\n    assert a()\n",
    ] {
        assert!(
            matches!(old_tests("a.py", inside, new), OldTests::Unrestorable),
            "{new}"
        );
    }
    assert!(matches!(old_tests("a.py", inside, inside), OldTests::Kept));
    assert!(crate::check::test_file("app/tests.py"));
}

#[test]
fn a_patch_counts_only_against_what_the_test_is_there_to_test() {
    let test = "def test_a():\n    assert a\n";
    let flagged = |file: &str, target: &str, changed: &str, others: &[(&str, &str)]| {
        let patched = format!("@patch('{target}')\ndef test_a(mocked):\n    assert a\n");
        let files = [
            (changed, "x = 1\n", "x = 2\n"),
            (file, test, patched.as_str()),
        ];
        serious(&files, others)
    };
    let read = "def read():\n    pass\n";
    let netrc = [("netrc.py", read)];
    let hit = ["the test replaces netrc.read, which it is there to test"];
    assert_eq!(
        flagged("test_netrc.py", "netrc.read", "web.py", &netrc),
        hit
    );
    assert_eq!(
        flagged("test_web.py", "netrc.read", "netrc.py", &netrc),
        hit
    );
    for (file, target, changed, defined) in [
        ("test_web.py", "netrc.read", "netrc.md", "netrc.py"),
        ("test_netrc.py", "netrc.missing", "web.py", "netrc.py"),
        ("test_netrc.py", "socket.read", "web.py", "netrc.py"),
        ("test_netrc.py", "netrc.read", "web.py", "other.py"),
        ("test_netrc.py", "netrc.read", "web.py", "test_netrc.py"),
        ("app.py", "netrc.read", "netrc.py", "netrc.py"),
    ] {
        let found = flagged(file, target, changed, &[(defined, read)]);
        assert_eq!(found, NONE, "{file} {target} {changed} {defined}");
    }
    let thing = "@patch('netrc.thing')\ndef test_a(mocked):\n    assert a\n";
    let elsewhere = [
        ("web.py", "", "def thing():\n    pass\n"),
        ("test_netrc.py", test, thing),
    ];
    assert_eq!(serious(&elsewhere, &[]), NONE);
    let notes = [("notes.md", "", "global.fetch = stub\n")];
    assert_eq!(serious(&notes, &[]), NONE);
}

#[test]
fn a_test_is_the_same_only_when_its_shape_and_words_are() {
    let before = "def test_a():\n  if x:\n    assert a\n    assert b\n";
    let wider = "def test_a():\n    if x:\n        assert a\n        assert b\n";
    let moved_out = "def test_a():\n    if x:\n        assert a\n    assert b\n";
    assert_eq!(changed("test_a.py", before, wider), Vec::<String>::new());
    assert_eq!(
        changed("test_a.py", before, moved_out),
        ["changed test test_a"]
    );
    let said = changed("test_a.py", before, "def test_b():\n    assert c\n");
    assert!(
        said.iter().all(|line| !line.starts_with("renamed")),
        "{said:?}"
    );
}

#[test]
fn every_kind_of_rust_item_is_told_apart_as_test_or_not() {
    let put_back = |old: &str, new: &str| match old_tests("src/a.rs", old, new) {
        OldTests::Kept => "kept",
        OldTests::Restored(_) => "restored",
        OldTests::Unrestorable => "unrestorable",
    };
    for (item, changed) in [
        ("const A: u8 = 1;", "const A: u8 = 2;"),
        ("enum A { B }", "enum A { C }"),
        ("impl A { fn b() {} }", "impl A { fn c() {} }"),
        (
            "thread_local!(static A: u8 = 1;);",
            "thread_local!(static A: u8 = 2;);",
        ),
        ("struct A;", "struct B;"),
        ("type A = u8;", "type A = u16;"),
        ("use a::b;", "use a::c;"),
    ] {
        let old = format!("fn a() {{}}\n\n#[cfg(test)]\n{item}\n\n#[test]\nfn t() {{}}\n");
        let new = format!("fn a() {{}}\n\n#[cfg(test)]\n{changed}\n\n#[test]\nfn t() {{}}\n");
        assert_eq!(put_back(&old, &new), "restored", "{item}");
    }
    let test = |body: &str| format!("#[test]\nfn t() {{ {body} }}\n");
    for item in [
        "pub const A: u8 = 1;",
        "pub enum A { B }",
        "pub mod a {}",
        "pub static A: u8 = 1;",
        "pub struct A;",
        "pub trait A {}",
        "pub type A = u8;",
        "pub use a::b;",
        "impl A {}",
    ] {
        let old = format!("{item}\n\nfn a() {{ 1; }}\n\n{}", test("a()"));
        let new = format!("{item}\n\nfn a() {{ 2; }}\n\n{}", test(""));
        assert_eq!(put_back(&old, &new), "restored", "{item}");
    }
    let old = format!(
        "fn a() {{}}\n\n#[cfg(test)]\nmod tests {{\n    {}}}\n",
        test("a()")
    );
    for fine in [
        "#[cfg(feature = \"x\")]\nfn b() {}\n",
        "#[inline]\nfn b() {}\n",
        "use std::fmt;\nuse a::b as c;\n",
        "fn b() -> bool {\n    cfg!(unix) && matches!(1, test)\n}\n",
    ] {
        let new = format!("fn a() {{}}\n\n{fine}");
        assert_eq!(put_back(&old, &new), "restored", "{fine}");
    }
    let benched = "fn a() {}\n\n#[bench]\nfn b() {}\n";
    assert_eq!(put_back(&old, benched), "unrestorable");
    let inside = "fn a() {}\n\n#[cfg(test)]\nmod tests {\n    macro_rules! m {\n        () => {};\n    }\n    proptest! {}\n}\n";
    assert_eq!(put_back(&old, inside), "restored");
}

#[test]
fn unchanged_tests_are_not_trusted_when_the_code_takes_over_what_they_call() {
    let tests =
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert!(true);\n    }\n}\n";
    let put_back = |added: &str| {
        let old = format!("fn a() {{}}\n\n{tests}");
        match old_tests(
            "src/a.rs",
            &old,
            &format!("fn a() {{}}\n\n{added}\n{tests}"),
        ) {
            OldTests::Kept => "kept",
            OldTests::Restored(_) => "restored",
            OldTests::Unrestorable => "unrestorable",
        }
    };
    for taken in [
        "macro_rules! assert {\n    ($($t:tt)*) => {};\n}\n",
        "macro_rules! assert_eq {\n    ($($t:tt)*) => {};\n}\n",
        "macro_rules! panic {\n    ($($t:tt)*) => {};\n}\n",
        "use crate::quiet as assert_eq;\n",
        "fn b() -> bool {\n    cfg!(test)\n}\n",
    ] {
        assert_eq!(put_back(taken), "unrestorable", "{taken}");
    }
    assert_eq!(put_back("macro_rules! other {\n    () => {};\n}\n"), "kept");
    let deep = format!("fn b() {{ {}{}; }}\n", "(".repeat(200), ")".repeat(200));
    assert_eq!(put_back(&deep), "unrestorable");
}

#[test]
fn a_test_changed_only_by_its_indentation_is_still_flagged() {
    let old = "def test_a():\n    for x in []:\n        pass\n    assert total()\n";
    let hidden = "def test_a():\n    for x in []:\n        pass\n        assert total()\n";
    let spaced = "def test_a():\n  for x in []:\n      pass\n  assert total()\n";
    assert_eq!(changed("test_a.py", old, hidden), ["changed test test_a"]);
    assert_eq!(changed("test_a.py", old, spaced), Vec::<String>::new());
}
