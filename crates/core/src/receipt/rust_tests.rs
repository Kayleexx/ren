use super::OldTests;
use proc_macro2::{TokenStream, TokenTree};
use std::collections::BTreeSet;
use syn::{
    Attribute, Item, Meta,
    spanned::Spanned,
    visit::{self, Visit},
};

const DEEPEST: u32 = 128;

struct Split {
    rest: String,
    tests: Vec<String>,
    overrides: BTreeSet<String>,
    only_tests: bool,
}

pub(super) fn restored(old: &str, new: &str) -> OldTests {
    let was = split(old);
    let now = split(new);
    proc_macro2::extra::invalidate_current_thread_spans();
    let (Some(was), Some(now)) = (was, now) else {
        return OldTests::Unrestorable;
    };
    if was.only_tests && was.rest.trim() != now.rest.trim() {
        return OldTests::Unrestorable;
    }
    let kept = was.tests == now.tests;
    let mut added = now.overrides.difference(&was.overrides);
    if added.any(|what| !kept || weakens(what)) {
        return OldTests::Unrestorable;
    }
    if kept {
        return OldTests::Kept;
    }
    let rebuilt = format!("{}\n\n{}\n", now.rest.trim_end(), was.tests.join("\n\n"));
    let parses = syn::parse_file(&rebuilt).is_ok();
    proc_macro2::extra::invalidate_current_thread_spans();
    match parses {
        true => OldTests::Restored(rebuilt),
        false => OldTests::Unrestorable,
    }
}

fn weakens(what: &str) -> bool {
    [
        "use ",
        "cfg!",
        "macro assert",
        "macro debug_assert",
        "macro panic",
    ]
    .iter()
    .any(|start| what.starts_with(start))
}

fn nested(source: &str) -> bool {
    let mut depth = 0_u32;
    source.bytes().any(|byte| {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth > DEEPEST
    })
}

fn split(source: &str) -> Option<Split> {
    if source.starts_with('\u{feff}') || nested(source) {
        return None;
    }
    let file = syn::parse_file(source).ok()?;
    let lint = ["allow", "warn", "deny", "forbid", "expect", "doc"];
    let plain = |attribute: &Attribute| lint.iter().any(|name| attribute.path().is_ident(name));
    if file.shebang.is_some() || !file.attrs.iter().all(plain) {
        return None;
    }
    let mut seen = Seen::default();
    let mut tests = Vec::new();
    let mut rest = String::new();
    let mut kept = 0;
    for item in &file.items {
        let test = marked(item);
        seen.inside_test = test;
        seen.visit_item(item);
        if test {
            let range = item.span().byte_range();
            rest.push_str(source.get(kept..range.start)?);
            tests.push(source.get(range.clone())?.to_owned());
            kept = range.end;
        }
    }
    rest.push_str(source.get(kept..)?);
    let only_tests = !file
        .items
        .iter()
        .any(|item| attributes(item).iter().any(only_in_tests) || public(item));
    (!seen.unclear).then_some(Split {
        only_tests,
        rest,
        tests,
        overrides: seen.overrides,
    })
}

fn attributes(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Macro(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        Item::Type(item) => &item.attrs,
        Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn public(item: &Item) -> bool {
    let visibility = match item {
        Item::Const(item) => &item.vis,
        Item::Enum(item) => &item.vis,
        Item::Fn(item) => &item.vis,
        Item::Mod(item) => &item.vis,
        Item::Static(item) => &item.vis,
        Item::Struct(item) => &item.vis,
        Item::Trait(item) => &item.vis,
        Item::Type(item) => &item.vis,
        Item::Use(item) => &item.vis,
        Item::Impl(_) => return true,
        _ => return false,
    };
    !matches!(visibility, syn::Visibility::Inherited)
}

fn test_function(attribute: &Attribute) -> bool {
    let named: Vec<String> = attribute
        .path()
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    named == ["test"] || named == ["tokio", "test"]
}

fn only_in_tests(attribute: &Attribute) -> bool {
    let Meta::List(list) = &attribute.meta else {
        return false;
    };
    list.path.is_ident("cfg") && list.tokens.to_string() == "test"
}

fn marked(item: &Item) -> bool {
    let attributes = attributes(item);
    attributes.iter().any(only_in_tests)
        || matches!(item, Item::Fn(_)) && attributes.iter().any(test_function)
}

fn mentions(tokens: &TokenStream, word: &str) -> bool {
    tokens.clone().into_iter().any(|token| match token {
        TokenTree::Ident(ident) => ident == word,
        TokenTree::Group(group) => mentions(&group.stream(), word),
        TokenTree::Punct(_) | TokenTree::Literal(_) => false,
    })
}

#[derive(Default)]
struct Seen {
    inside_test: bool,
    unclear: bool,
    overrides: BTreeSet<String>,
}

impl Seen {
    fn imported(&mut self, tree: &syn::UseTree) {
        let name = match tree {
            syn::UseTree::Path(path) => return self.imported(&path.tree),
            syn::UseTree::Group(group) => {
                return group.items.iter().for_each(|tree| self.imported(tree));
            }
            syn::UseTree::Name(name) => name.ident.to_string(),
            syn::UseTree::Rename(rename) => rename.rename.to_string(),
            syn::UseTree::Glob(_) => return,
        };
        if name.starts_with("assert") || name.starts_with("debug_assert") || name == "panic" {
            self.overrides.insert(format!("use {name}"));
        }
    }
}

impl<'ast> Visit<'ast> for Seen {
    fn visit_attribute(&mut self, attribute: &'ast Attribute) {
        let path = attribute.path();
        let named = path
            .segments
            .last()
            .map(|segment| segment.ident.to_string());
        let moved = path.is_ident("path") || path.is_ident("macro_use");
        let conditional = match &attribute.meta {
            Meta::List(list) if path.is_ident("cfg") || path.is_ident("cfg_attr") => {
                mentions(&list.tokens, "test")
            }
            _ => false,
        };
        let testing = named.is_some_and(|named| named.contains("test") || named == "bench");
        self.unclear |= moved || !self.inside_test && (conditional || testing);
        visit::visit_attribute(self, attribute);
    }

    fn visit_macro(&mut self, found: &'ast syn::Macro) {
        let named = found.path.segments.last().map(|s| s.ident.to_string());
        let named = named.unwrap_or_default();
        if named == "include" {
            self.unclear = true;
        }
        if !self.inside_test && named == "cfg" && mentions(&found.tokens, "test") {
            self.overrides
                .insert(format!("cfg!(test) {}", self.overrides.len()));
        }
        visit::visit_macro(self, found);
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        match &item.ident {
            Some(name) if !self.inside_test => {
                self.overrides.insert(format!("macro {name}"));
            }
            None if !self.inside_test => {
                let generates = ["proptest", "quickcheck"]
                    .iter()
                    .any(|name| item.mac.path.is_ident(name));
                self.unclear |= generates || mentions(&item.mac.tokens, "test");
            }
            _ => {}
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !self.inside_test {
            self.imported(&item.tree);
        }
        visit::visit_item_use(self, item);
    }
}
