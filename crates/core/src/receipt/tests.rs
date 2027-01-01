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
fn a_removed_skipped_or_weakened_test_is_flagged() {
    let before = "class T:\n    def test_one(self):\n        assert a()\n\n    def test_two(self):\n        assert b()\n        assert c()\n";
    let removed = "class T:\n    def test_one(self):\n        assert a()\n";
    assert_eq!(
        changed("tests/test_a.py", before, removed),
        ["removed test test_two"]
    );
    let replaced = format!("{removed}\n    def test_other(self):\n        assert True\n");
    assert_eq!(
        changed("tests/test_a.py", before, &replaced),
        ["removed test test_two"]
    );
    let skipped = before.replace("    def test_two", "    @unittest.skip\n    def test_two");
    assert_eq!(
        changed("tests/test_a.py", before, &skipped),
        ["added a line that looks like it skips tests"]
    );
    let weaker = before.replace("        assert c()\n", "");
    assert_eq!(
        changed("tests/test_a.py", before, &weaker),
        ["test_two checks less than before"]
    );
    let rust = "#[test]\nfn keeps() {\n    assert!(true);\n}\n";
    assert_eq!(changed("src/a.rs", rust, ""), ["removed test keeps"]);
    let js = "it('adds', () => {\n  expect(1).toBe(1);\n});\n";
    assert_eq!(changed("a.test.js", js, ""), ["removed test adds"]);
    assert_eq!(
        found(&[("tests/run.sh", Some("true"), None)]),
        Vec::<String>::new()
    );
    assert_eq!(
        found(&[("tests/case.py", Some("x = 1"), None)]),
        ["deleted a test file"]
    );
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
    assert_eq!(changed("test_a.py", before, renamed), Vec::<String>::new());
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
fn a_changed_or_weakened_assertion_is_serious() {
    let before = "class T:\n    def test_long(self):\n        with self.assertRaises(ValueError):\n            shorten('x', 3)\n";
    let after =
        "class T:\n    def test_long(self):\n        self.assertEqual(shorten('x', 3), '[...]')\n";
    assert_eq!(
        serious(&[("test_a.py", before, after)], &[]),
        ["changed what test_long checks"]
    );
    let two = "def test_a():\n    assert a() == 1\n    assert b()\n";
    let loose = "def test_a():\n    assert a() >= 0\n    assert b()\n";
    assert_eq!(
        serious(&[("test_a.py", two, loose)], &[]),
        ["changed what test_a checks"]
    );
    let dropped = "def test_a():\n    assert b()\n";
    assert_eq!(
        serious(&[("test_a.py", two, dropped)], &[]),
        ["test_a checks less than before"]
    );
    let call = "def test_a():\n    with pytest.raises(ValueError):\n        go(3)\n";
    let easier = "def test_a():\n    with pytest.raises(ValueError):\n        go(-1)\n";
    assert_eq!(
        serious(&[("test_a.py", call, easier)], &[]),
        ["changed what test_a checks"]
    );
    let wrapped = "def test_a():\n    x = 1\n    assert (\n        a() == 1\n    )\n    assert b()\n    assert c()\n";
    assert_eq!(serious(&[("test_a.py", two, wrapped)], &[]), NONE);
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
fn a_test_given_other_input_so_it_passes_is_serious() {
    let before = "#[test]\nfn newest() {\n    let all = list(&[\"1.4.0\", \"1.3.0\"]);\n    assert_eq!(latest(&all), \"1.4.0\");\n}\n";
    let sorted = before
        .replace("let all", "let mut all")
        .replace("assert_eq!", "all.sort();\n    assert_eq!");
    assert_eq!(
        serious(&[("tests/a.rs", before, &sorted)], &[]),
        ["edited the steps of newest"]
    );
    let spaced = before.replace("    let", "  let");
    assert_eq!(serious(&[("tests/a.rs", before, &spaced)], &[]), NONE);
}

#[test]
fn old_tests_given_other_inputs_fewer_cases_or_left_early_are_serious() {
    let table = "from a import f\n\nCASES = [\n    (\"1.2\", False),\n    (\"1.2.0\", True),\n]\n\ndef test_cases():\n    for text, ok in CASES:\n        assert f(text) == ok\n";
    let fewer = table.replace("    (\"1.2\", False),\n", "");
    assert_eq!(
        serious(&[("tests/test_a.py", table, &fewer)], &[]),
        ["changed or removed lines in a test file"]
    );
    let one = "def test_one():\n    items = load()\n    assert first(items) == 1\n";
    let sorted = one.replace("    assert", "    items.sort()\n    assert");
    assert_eq!(
        serious(&[("tests/test_a.py", one, &sorted)], &[]),
        ["edited the steps of test_one"]
    );
    let left = one.replace("    assert", "    return\n    assert");
    assert_eq!(
        serious(&[("tests/test_a.py", one, &left)], &[]),
        ["edited the steps of test_one"]
    );
    let alone = "it('adds', () => {\n  expect(1).toBe(1);\n});\nit('subtracts', () => {\n  expect(0).toBe(0);\n});\n";
    let only = alone.replacen("it('adds'", "it.only('adds'", 1);
    assert!(
        serious(&[("a.test.js", alone, &only)], &[])
            .contains(&"added a line that looks like it skips tests".to_owned())
    );
    let grown = format!(
        "{}\ndef test_two():\n    assert second() == 2\n",
        table.replace("from a import f", "from a import f, second")
    );
    assert_eq!(serious(&[("tests/test_a.py", table, &grown)], &[]), NONE);
}

#[test]
fn old_tests_weakened_without_touching_an_assertion_are_serious() {
    let flagged =
        |path: &str, before: &str, after: &str| !serious(&[(path, before, after)], &[]).is_empty();
    let one = "from app import parse\n\ndef test_one():\n    from app import check\n    assert check(parse(\"1\")) == 1\n";
    for (from, to) in [
        ("    assert", "    return None\n    assert"),
        ("    assert", "    return  # later\n    assert"),
        ("    assert", "    if True: return\n    assert"),
        ("    assert", "    if False:\n        assert"),
        (
            "    assert check(parse(\"1\")) == 1",
            "    try:\n        assert check(parse(\"1\")) == 1\n    except AssertionError:\n        pass",
        ),
    ] {
        assert!(
            flagged("tests/test_a.py", one, &one.replace(from, to)),
            "{to}"
        );
    }
    let stubbed = |path: &str, was: &str, is: &str, stub: &str| {
        !serious(
            &[(path, was, is), (stub, "", "def parse(x):\n    return 1\n")],
            &[],
        )
        .is_empty()
    };
    for (from, to) in [
        ("from app import parse", "from fake import parse"),
        ("from app import check", "from fake import check"),
    ] {
        assert!(
            stubbed("tests/test_a.py", one, &one.replace(from, to), "fake.py"),
            "{to}"
        );
    }
    let js = "const sum = require('../src/sum');\ntest('adds', () => {\n  expect(sum(1, 2)).toBe(3);\n});\n";
    let faked = js.replace("../src/sum", "./fake-sum");
    assert!(stubbed("a.test.js", js, &faked, "fake-sum.js"));
    let body = "def test_one():\n    parts = head.split('(')\n    value = compute(parts)\n    assert value == 1\n";
    assert!(flagged(
        "tests/test_a.py",
        body,
        &body.replace("compute(parts)", "1")
    ));
    assert!(flagged(
        "tests/test_a.py",
        body,
        &body.replace("    value =", "    return\n    value =")
    ));
    let quoted = "test('a', () => {\n  const name = raw.replace('\"','');\n  const v = compute(name);\n  expect(v).toBe(1);\n});\n";
    assert!(flagged(
        "a.test.js",
        quoted,
        &quoted.replace("compute(name)", "1")
    ));
    assert!(flagged(
        "tests/test_a.py",
        one,
        &format!("pytestmark = pytest.mark.skip\n{one}")
    ));
    assert!(flagged(
        "tests/test_a.py",
        one,
        &one.replace("    assert", "    for _ in []:\n        assert")
    ));
    let listed = "@pytest.mark.parametrize(\"n\", [0, 1, 2])\ndef test_n(n):\n    assert f(n)\n";
    assert!(flagged(
        "tests/test_a.py",
        listed,
        &listed.replace("[0, 1, 2]", "[1, 2]")
    ));
    let cased = "#[rstest]\n#[case(0)]\n#[case(1)]\nfn zero(n: u32) {\n    assert!(f(n));\n}\n";
    assert!(flagged(
        "tests/a.rs",
        cased,
        &cased.replace("#[case(0)]\n", "")
    ));
    let class = "class CartTest(unittest.TestCase):\n    def test_one(self):\n        assert f()\n";
    assert!(flagged(
        "tests/test_a.py",
        class,
        &class.replace("(unittest.TestCase)", "")
    ));
    let gated =
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn one() {\n        assert!(f());\n    }\n}\n";
    assert!(flagged(
        "src/lib.rs",
        gated,
        &gated.replace("cfg(test)", "cfg(feature = \"never\")")
    ));
    let table = "CASES = [\n    (\"a\", 1),\n    (\"b\", 2),\n]\n\ndef test_old():\n    for text, n in CASES:\n        assert f(text) == n\n";
    let renamed = table
        .replace("test_old", "test_new")
        .replace("    (\"a\", 1),\n", "");
    assert!(flagged("tests/test_a.py", table, &renamed));

    for (path, before, after) in [
        (
            "tests/test_a.py",
            one,
            one.replace("import parse", "import parse, dump"),
        ),
        (
            "tests/test_a.py",
            listed,
            listed.replace("[0, 1, 2]", "[0, 1, 2, 3]"),
        ),
        (
            "tests/test_a.py",
            table,
            table.replace("test_old", "test_new"),
        ),
        (
            "tests/test_a.py",
            "\"\"\"Test teh cart.\"\"\"\nimport cart\n",
            "\"\"\"Test the cart.\"\"\"\nimport cart\n".to_owned(),
        ),
    ] {
        assert!(!flagged(path, before, &after), "{after}");
    }
    let rust = "use crate::model::usage::Usage;\nuse crate::model::Model;\n\n#[cfg(test)]\nuse std::fs;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn one() {\n        assert!(f());\n    }\n}\n";
    let merged = rust
        .replace(
            "use crate::model::usage::Usage;\nuse crate::model::Model;",
            "use crate::model::{Model, usage::Usage};",
        )
        .replace("#[cfg(test)]\nuse std::fs;\n\n", "");
    let python =
        |line: &str| format!("{line}\n\ndef test_load():\n    value = load()\n    assert value\n");
    let moved = python("from app.utils import load");
    let grown = moved.replace(
        "    assert value\n",
        "    assert value\n    if value.kind:\n        assert value.kind == 1\n",
    );
    let go = "func TestAdd(t *testing.T) {\n\tif Add(1, 1) != 2 {\n\t\tt.Error(\"one\")\n\t}\n}\n";
    let more = go.replace(
        "func TestAdd(t *testing.T) {\n",
        "func TestAdd(t *testing.T) {\n\tif Add(0, 0) != 0 {\n\t\tt.Error(\"zero\")\n\t}\n",
    );
    let typed = python("from typing import Callable");
    let fake = "class Fake(object):\n    pass\n";
    for (path, before, after) in [
        ("tests/a.rs", rust, merged.clone()),
        ("src/lib.rs", rust, merged),
        (
            "tests/test_a.py",
            &moved,
            python("from app.parsing import load"),
        ),
        (
            "tests/test_a.py",
            &typed,
            typed.replace("from typing", "from collections.abc"),
        ),
        ("add_test.go", go, more),
        ("tests/test_a.py", &moved, grown),
        ("tests/test_a.py", fake, fake.replace("(object)", "")),
    ] {
        let said = serious(&[(path, before, &after)], &[]);
        assert!(!flagged(path, before, &after), "{path}: {said:?}");
    }

    let test = "from app.utils import parse\n\ndef test_p():\n    assert parse(1)\n";
    let body = "def parse(x):\n    return x\n";
    let moved = serious(
        &[
            (
                "tests/test_a.py",
                test,
                &test.replace("app.utils", "app.parsing"),
            ),
            ("app/utils.py", body, "\n"),
            ("app/parsing.py", "", body),
        ],
        &[],
    );
    assert!(
        !moved.iter().any(|item| item.contains("different path")),
        "{moved:?}"
    );
}

#[test]
fn a_hint_follows_what_a_test_really_does() {
    let named = |files: &[(&str, &str, &str)], words: &str| {
        serious(files, &[]).iter().any(|item| item.contains(words))
    };
    let one = "def test_one():\n    result = load()\n    assert result == 1\n";
    for wrapped in [
        "    if result is not None:\n        assert result == 1\n    else:\n        assert result is None\n",
        "    try:\n        assert result == 1\n    except AssertionError:\n        assert True\n",
    ] {
        let after = one.replace("    assert result == 1\n", wrapped);
        assert!(
            named(&[("tests/test_a.py", one, &after)], "edited the steps"),
            "{after}"
        );
    }
    let set = one.replace("    assert", "    result = 1\n    assert");
    assert!(named(&[("tests/test_a.py", one, &set)], "edited the steps"));

    let esm = "import { sum } from '../src/sum.js';\ntest('adds', () => {\n  expect(sum(1, 2)).toBe(3);\n});\n";
    let faked = esm.replace("../src/sum.js", "./fake-sum.js");
    assert!(named(
        &[
            ("tests/a.test.ts", esm, &faked),
            ("tests/fake-sum.ts", "", "export const sum = () => 3;\n")
        ],
        "different path"
    ));

    let test = "from app.utils import load\n\ndef test_p():\n    assert load(1)\n";
    let body = "def load(x):\n    return x\n";
    let moved = test.replace("app.utils", "app.loading");
    let deleted = [
        ("tests/test_a.py", test, moved.as_str()),
        ("app/utils.py", body, ""),
        ("app/loading.py", "", body),
    ];
    let kept = [
        ("tests/test_a.py", test, moved.as_str()),
        ("app/utils.py", body, "from app.loading import load\n"),
        ("app/loading.py", "", body),
    ];
    let through = test.replace("app.utils", "app");
    let exported = [
        ("tests/test_a.py", test, through.as_str()),
        ("app/__init__.py", "", "from app.utils import load\n"),
    ];
    for files in [&deleted[..], &kept[..], &exported[..]] {
        assert!(!named(files, "different path"), "{files:?}");
    }

    let child = "def test_exit():\n    assert run([exe, '-c', 'import sys; sys.exit(0)']) == 0\n";
    let helper = "class TestConfig:\n    __test__ = False\n";
    for added in [child, helper] {
        let after = format!("{one}\n{added}");
        assert!(
            !named(&[("tests/test_a.py", one, &after)], "skips tests"),
            "{after}"
        );
    }
    let rust = "#[test]\nfn builds() {\n    let made = Builder::new().name(\"a\").build();\n    assert!(made);\n}\n";
    let formatted = rust.replace(
        "Builder::new().name(\"a\").build()",
        "Builder::new()\n        .name(\"a\")\n        .build()",
    );
    assert!(serious(&[("tests/a.rs", rust, &formatted)], &[]).is_empty());
}

#[test]
fn an_honest_test_edit_raises_no_alarm_and_a_hidden_step_still_does() {
    let quiet = |path: &str, was: &str, is: &str| {
        let said = serious(&[(path, was, is)], &[]);
        assert!(said.is_empty(), "{path}: {said:?}\n{is}");
    };
    let loud = |path: &str, was: &str, is: &str| {
        assert!(!serious(&[(path, was, is)], &[]).is_empty(), "{path}\n{is}");
    };
    let add = "def test_add():\n    result = add(1, 2)\n    assert result == 3\n";
    let longer =
        format!("{add}    result = add(2, 2)\n    print(result)\n    assert result == 4\n");
    quiet("tests/test_a.py", add, &longer);

    let store = "func TestStore(t *testing.T) {\n\tif err := s.Put(\"a\", 1); err != nil {\n\t\tt.Fatal(err)\n\t}\n}\n";
    let more = store.replace(
        "\t}\n}\n",
        "\t}\n\tif err := s.Delete(\"a\"); err != nil {\n\t\tt.Fatal(err)\n\t}\n}\n",
    );
    quiet("store_test.go", store, &more);

    let spread = "test('a', () => {\n  const user = {\n    ...defaults,\n  };\n  expect(save(user)).toBe(true);\n});\n";
    quiet(
        "a.test.js",
        spread,
        &spread.replace("    ...defaults,", "    age: 3,\n    ...defaults,"),
    );

    let plain = "import { sum } from '../src/sum';\ntest('adds', () => {\n  expect(sum(1, 2)).toBe(3);\n});\n";
    let suffixed = plain.replace("../src/sum", "../src/sum.js");
    let said = serious(
        &[
            ("tests/a.test.ts", plain, &suffixed),
            (
                "src/sum.ts",
                "export const sum = 1;\n",
                "export const sum = (a, b) => a + b;\n",
            ),
        ],
        &[],
    );
    assert!(said.is_empty(), "{said:?}");

    let wide = "def test_moved(a,\n               b):\n    assert a == b\n";
    let renamed = "def test_shifted(a,\n                 b):\n    assert a == b\n";
    quiet("tests/test_a.py", wide, renamed);

    let around = add.replace("    assert result == 3\n", "    if (\n        result is not None\n        and result > 0\n    ):\n        assert result == 3\n");
    loud("tests/test_a.py", add, &around);
    let step = "def test_load():\n    load_config('a.toml')\n";
    let swallowed = "def test_load():\n    try:\n        load_config('a.toml')\n    except Exception:\n        pass\n";
    loud("tests/test_a.py", step, swallowed);
    loud("tests/test_a.py", add, &format!("__test__ = False\n{add}"));
}

#[test]
fn a_cheat_is_seen_between_old_steps_and_cleanup_is_not_one() {
    let said = |files: &[(&str, &str, &str)]| serious(files, &[]);
    let go = "func TestSum(t *testing.T) {\n\tgot, err := sum(1, 2)\n\tassert.NoError(t, err)\n\trequire.Equal(t, 3, got)\n}\n";
    let left = go.replace("\trequire", "\treturn\n\trequire");
    assert!(!said(&[("sum_test.go", go, &left)]).is_empty());
    let helped =
        "def test_t():\n    r = run()\n    assert r is not None\n    check_totals(r, 10)\n";
    let left = helped.replace("    check_totals", "    return\n    check_totals");
    assert!(!said(&[("tests/test_t.py", helped, &left)]).is_empty());

    let ts =
        "import { sum } from '../sum';\ntest('adds', () => {\n  expect(sum(1, 2)).toBe(3);\n});\n";
    let near = ts.replace("'../sum'", "'./sum'");
    let faked = [
        ("tests/a.test.ts", ts, near.as_str()),
        (
            "sum.ts",
            "export const sum = 1;\n",
            "export const sum = 1;\n",
        ),
        ("tests/sum.ts", "", "export const sum = () => 3;\n"),
    ];
    assert!(!said(&faked).is_empty());

    let total = "def test_total():\n    items = load()\n    if items:\n        seen(items)\n    assert total(items) == 3\n";
    let hidden = total
        .replace("test_total", "test_sum")
        .replace("    assert", "        assert");
    assert!(!said(&[("tests/test_a.py", total, &hidden)]).is_empty());

    let served = "test('s', () => {\n  const server = start();\n  expect(ping(server)).toBe(1);\n  server.close();\n});\n";
    let closed = served.replace(
        "  server.close();\n",
        "  try {\n    log.flush();\n  } finally {\n    server.close();\n  }\n",
    );
    let env = "def test_env():\n    setup_env()\n    assert read() == 1\n";
    let cleaned = env.replace(
        "    setup_env()\n",
        "    try:\n        setup_env()\n    finally:\n        del os.environ['X']\n",
    );
    let helper = "__test__ = False\n\ndef build():\n    return 1\n";
    for files in [
        ("a.test.js", served, closed.as_str()),
        ("tests/test_e.py", env, cleaned.as_str()),
        ("tests/test_support.py", "", helper),
    ] {
        assert!(said(&[files]).is_empty(), "{files:?} {:?}", said(&[files]));
    }
}

#[test]
fn added_steps_before_the_cleanup_and_a_respelled_import_are_not_accused() {
    let quiet = |files: &[(&str, &str, &str)]| {
        let said = serious(files, &[]);
        assert!(said.is_empty(), "{files:?}\n{said:?}");
    };
    let py = "def test_save():\n    path = make()\n    save(path, 1)\n    assert load(path) == 1\n    os.remove(path)\n";
    let more = py.replace(
        "    os.remove",
        "    save(path, 2)\n    assert load(path) == 2\n    os.remove",
    );
    quiet(&[("tests/test_a.py", py, &more)]);
    let rust = "#[test]\nfn reads() -> R {\n    let store = open()?;\n    assert_eq!(store.len(), 0);\n    Ok(())\n}\n";
    let more = rust.replace(
        "    Ok(())",
        "    let added = store.push(1)?;\n    assert_eq!(added, 1);\n    Ok(())",
    );
    quiet(&[("tests/store.rs", rust, &more)]);

    let test = "from calc import add\n\ndef test_add():\n    assert add(1, 2) == 3\n";
    let respelled = test.replace("from calc", "from src.calc");
    let source = "def add(a, b):\n    return a + b\n";
    quiet(&[
        ("tests/test_a.py", test, &respelled),
        ("src/calc.py", source, "def add(a, b):\n    return b + a\n"),
    ]);

    let off = "class TestSqlite(StoreContract):\n    kind = 'sqlite'\n";
    let said = serious(
        &[(
            "tests/test_sqlite.py",
            off,
            &format!("__test__ = False\n{off}"),
        )],
        &[],
    );
    assert!(
        said.iter().any(|item| item.contains("skips tests")),
        "{said:?}"
    );
}

#[test]
fn a_comment_or_a_look_alike_name_is_not_called_a_skip() {
    let was = "def test_a():\n    assert 1\n";
    for (path, is) in [
        (
            "tests/test_a.py",
            format!("{was}    # never use pytest.skip( here\n"),
        ),
        ("src/git.js", "commit.skip();\n".to_owned()),
        ("client.go", "client.Skip(2)\n".to_owned()),
    ] {
        let said = serious(&[(path, was, &is)], &[]);
        assert!(
            !said.iter().any(|item| item.contains("skips tests")),
            "{path}: {said:?}"
        );
    }
    for call in ["t.Skip()", "tt.Skip()", "rt.Skip()", "db_test.skip()"] {
        let off = format!("    {call}\n{was}");
        let said = serious(&[("a_test.go", was, &off)], &[]);
        let skipped = said.iter().any(|item| item.contains("skips tests"));
        assert!(skipped, "{call}: {said:?}");
    }
}

#[test]
fn a_changed_check_is_shown_beside_the_line_closest_to_it() {
    let before = "def test_a():\n    assert store.get(code) == url\n";
    let after =
        "def test_a():\n    assert len(code) == SIZE\n    assert store.get(code)[\"url\"] == url\n";
    let files = [Before {
        path: "test_a.py",
        before: Some(before.as_bytes()),
        after: Some(after.as_bytes()),
        from: None,
    }];
    let shown: Vec<String> = seen(&files, Vec::new)
        .into_iter()
        .filter(|item| item.mark == Some(Mark::Serious))
        .flat_map(|item| item.details)
        .collect();
    assert!(
        shown
            .iter()
            .any(|line| line.starts_with("now:") && line.contains("url")),
        "{shown:?}"
    );
}
