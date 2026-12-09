//! What the syntax tree says about a file's structure: its outline (classes,
//! functions and the like with their nesting), the chain of them around an
//! offset, and the lines of a Python file that can be run. Plain data from
//! the Tree-sitter grammars the editor already loads; nothing here needs a
//! language server.
use crate::editor_syntax::{self, Session};
use socode_core::code::run::JS_SUITE_SEPARATOR;
use std::{ops::Range, sync::Mutex};
use tree_sitter::{Node, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Interface,
    /// A Rust `impl` block, named by its type.
    Impl,
    Module,
}
impl SymbolKind {
    /// Whether functions declared directly inside are methods.
    fn holds_methods(self) -> bool {
        matches!(
            self,
            Self::Class | Self::Struct | Self::Interface | Self::Impl | Self::Enum
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// The whole declaration, body included.
    pub range: Range<usize>,
    /// Just the name, where a jump to the symbol puts the caret.
    pub name_range: Range<usize>,
    /// Zero-based row of the declaration's first line.
    pub row: usize,
    /// How many symbols enclose it.
    pub depth: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunnableKind {
    TestFunction,
    TestClass,
    TestMethod,
    /// The `if __name__ == "__main__":` line.
    Main,
    /// Go's `func TestXxx(t *testing.T)`.
    GoTest,
    /// Go's `func main()` in `package main`.
    GoMain,
    /// A `test(...)` or `it(...)` call with a literal title.
    JsTest,
    /// A `describe(...)` call with a literal title.
    JsSuite,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Runnable {
    pub kind: RunnableKind,
    pub name: String,
    /// The classes around a test method or a nested test class, outermost
    /// first and joined with `::`. For a JavaScript test, the titles of the
    /// `describe` calls around it, joined with `JS_SUITE_SEPARATOR`.
    pub class_name: Option<String>,
    /// Zero-based row of the `def`, `class` or `if` line.
    pub row: usize,
    /// Zero-based row its last line is on.
    pub end_row: usize,
}

/// Whether `outline` knows what a symbol is in `language`.
pub(crate) fn has_rules(language: &str) -> bool {
    matches!(
        language,
        "python"
            | "javascript"
            | "typescript"
            | "typescriptreact"
            | "rust"
            | "go"
            | "java"
            | "c"
            | "cpp"
            | "ruby"
    )
}

/// The outline of a file in source order, parsed from scratch. Empty for a
/// language without a grammar or without symbol rules.
pub(crate) fn outline(path: &str, text: &str) -> Vec<Symbol> {
    let Some(mut session) = Session::new(path) else {
        return Vec::new();
    };
    match (session.tree(text), editor_syntax::language_id(path)) {
        (Some(tree), Some(language)) => outline_in(&tree, language, text),
        _ => Vec::new(),
    }
}

/// The outline from an editor's own session, which already has the tree.
pub(crate) fn outline_with(
    session: &Mutex<Option<Session>>,
    path: &str,
    text: &str,
) -> Vec<Symbol> {
    editor_syntax::with_tree(session, path, text, |tree, language| {
        outline_in(tree, language, text)
    })
    .unwrap_or_default()
}

/// The symbols around `offset`, outermost first: `[class, method]`.
pub(crate) fn chain_at(symbols: &[Symbol], offset: usize) -> Vec<&Symbol> {
    let mut chain: Vec<&Symbol> = Vec::new();
    for symbol in symbols {
        if symbol.range.start > offset {
            break;
        }
        if offset <= symbol.range.end {
            // Source order lists a parent before its children, so a symbol
            // at the depth of the last link replaces nothing: it nests.
            chain.truncate(symbol.depth);
            chain.push(symbol);
        }
    }
    chain
}

/// The chain around `offset` in one call, for callers without an outline.
pub(crate) fn enclosing(path: &str, text: &str, offset: usize) -> Vec<Symbol> {
    let symbols = outline(path, text);
    chain_at(&symbols, offset).into_iter().cloned().collect()
}

/// Whether `runnables` looks for anything in `language`.
pub(crate) fn has_runnables(language: &str) -> bool {
    matches!(
        language,
        "python" | "go" | "javascript" | "typescript" | "typescriptreact"
    )
}

/// What can be run from a file's own lines: its tests and its entry point.
/// The file's name is not judged here; a test only counts in a file its
/// runner collects.
pub(crate) fn runnables(path: &str, text: &str) -> Vec<Runnable> {
    let Some(tree) = Session::new(path).and_then(|mut session| session.tree(text)) else {
        return Vec::new();
    };
    match editor_syntax::language_id(path) {
        Some("python") => python_runnables_in(&tree, text),
        Some("go") => go_runnables_in(&tree, text),
        Some("javascript" | "typescript" | "typescriptreact") => {
            let mut runnables = Vec::new();
            js_runnables_in(tree.root_node(), text, &mut Vec::new(), &mut runnables, 0);
            runnables
        }
        _ => Vec::new(),
    }
}

/// What pytest and unittest would collect from a Python file, and its
/// `__main__` guard. The file's name is not judged here: pytest only looks
/// in `test_*.py` and `*_test.py` unless configured otherwise.
pub(crate) fn python_runnables(text: &str) -> Vec<Runnable> {
    Session::new("file.py")
        .and_then(|mut session| session.tree(text))
        .map(|tree| python_runnables_in(&tree, text))
        .unwrap_or_default()
}

pub(crate) fn python_runnables_with(
    session: &Mutex<Option<Session>>,
    path: &str,
    text: &str,
) -> Vec<Runnable> {
    editor_syntax::with_tree(session, path, text, |tree, language| {
        if language == "python" {
            python_runnables_in(tree, text)
        } else {
            Vec::new()
        }
    })
    .unwrap_or_default()
}

fn text_of<'a>(node: Node, text: &'a str) -> &'a str {
    text.get(node.byte_range()).unwrap_or("")
}

/// The name node of a C declarator, under its pointers and parameter lists.
fn c_declarator_name(mut node: Node) -> Option<Node> {
    for _ in 0..8 {
        match node.kind() {
            "identifier"
            | "field_identifier"
            | "qualified_identifier"
            | "destructor_name"
            | "operator_name"
            | "type_identifier" => return Some(node),
            _ => node = node.child_by_field_name("declarator")?,
        }
    }
    None
}

fn classify<'t>(
    node: Node<'t>,
    language: &str,
    parent: Option<SymbolKind>,
) -> Option<(SymbolKind, Node<'t>)> {
    let name = || node.child_by_field_name("name");
    let function = if parent.is_some_and(SymbolKind::holds_methods) {
        SymbolKind::Method
    } else {
        SymbolKind::Function
    };
    let kind = node.kind();
    Some(match language {
        "python" => match kind {
            "function_definition" => (function, name()?),
            "class_definition" => (SymbolKind::Class, name()?),
            _ => return None,
        },
        "javascript" | "typescript" | "typescriptreact" => match kind {
            "function_declaration" | "generator_function_declaration" => (function, name()?),
            "class_declaration" | "abstract_class_declaration" => (SymbolKind::Class, name()?),
            "method_definition" => (SymbolKind::Method, name()?),
            "interface_declaration" => (SymbolKind::Interface, name()?),
            "enum_declaration" => (SymbolKind::Enum, name()?),
            "variable_declarator"
                if node.child_by_field_name("value").is_some_and(|value| {
                    matches!(
                        value.kind(),
                        "arrow_function" | "function_expression" | "function"
                    )
                }) =>
            {
                (function, name().filter(|name| name.kind() == "identifier")?)
            }
            _ => return None,
        },
        "rust" => match kind {
            "function_item" => (function, name()?),
            "struct_item" => (SymbolKind::Struct, name()?),
            "enum_item" => (SymbolKind::Enum, name()?),
            "trait_item" => (SymbolKind::Interface, name()?),
            "impl_item" => (SymbolKind::Impl, node.child_by_field_name("type")?),
            "mod_item" => (SymbolKind::Module, name()?),
            _ => return None,
        },
        "go" => match kind {
            "function_declaration" => (SymbolKind::Function, name()?),
            "method_declaration" => (SymbolKind::Method, name()?),
            "type_spec" => (
                if node
                    .child_by_field_name("type")
                    .is_some_and(|ty| ty.kind() == "interface_type")
                {
                    SymbolKind::Interface
                } else {
                    SymbolKind::Struct
                },
                name()?,
            ),
            _ => return None,
        },
        "java" => match kind {
            "class_declaration" => (SymbolKind::Class, name()?),
            "interface_declaration" => (SymbolKind::Interface, name()?),
            "enum_declaration" => (SymbolKind::Enum, name()?),
            "method_declaration" | "constructor_declaration" => (SymbolKind::Method, name()?),
            _ => return None,
        },
        "c" | "cpp" => match kind {
            "function_definition" => (
                function,
                c_declarator_name(node.child_by_field_name("declarator")?)?,
            ),
            "class_specifier" if node.child_by_field_name("body").is_some() => {
                (SymbolKind::Class, name()?)
            }
            "struct_specifier" if node.child_by_field_name("body").is_some() => {
                (SymbolKind::Struct, name()?)
            }
            "enum_specifier" if node.child_by_field_name("body").is_some() => {
                (SymbolKind::Enum, name()?)
            }
            "namespace_definition" => (SymbolKind::Module, name()?),
            _ => return None,
        },
        "ruby" => match kind {
            "method" | "singleton_method" => (function, name()?),
            "class" => (SymbolKind::Class, name()?),
            "module" => (SymbolKind::Module, name()?),
            _ => return None,
        },
        _ => return None,
    })
}

pub(crate) fn outline_in(tree: &Tree, language: &str, text: &str) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    // The symbols the walk is inside of: where each ends, and its kind.
    let mut open: Vec<(usize, SymbolKind)> = Vec::new();
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        while open
            .last()
            .is_some_and(|(end, _)| *end <= node.start_byte())
        {
            open.pop();
        }
        if let Some((kind, name)) = classify(node, language, open.last().map(|(_, kind)| *kind)) {
            symbols.push(Symbol {
                name: text_of(name, text).to_owned(),
                kind,
                range: node.byte_range(),
                name_range: name.byte_range(),
                row: node.start_position().row,
                depth: open.len(),
            });
            open.push((node.end_byte(), kind));
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return symbols;
            }
        }
    }
}

/// A definition under its decorators.
fn undecorated(node: Node) -> Node {
    if node.kind() == "decorated_definition" {
        node.child_by_field_name("definition").unwrap_or(node)
    } else {
        node
    }
}

/// A test class and what it holds: its test methods, and the test classes
/// nested in it. `outer` is the classes around it, outermost first.
fn python_test_class(node: Node, text: &str, outer: &[&str], runnables: &mut Vec<Runnable>) {
    let Some(class) = node
        .child_by_field_name("name")
        .map(|name| text_of(name, text))
    else {
        return;
    };
    let unittest = node
        .child_by_field_name("superclasses")
        .is_some_and(|bases| {
            let mut cursor = bases.walk();
            bases
                .named_children(&mut cursor)
                .any(|base| text_of(base, text).ends_with("TestCase"))
        });
    let Some(body) = node.child_by_field_name("body") else {
        return;
    };
    let mut cursor = body.walk();
    let members: Vec<(Node, &str)> = body
        .named_children(&mut cursor)
        .map(undecorated)
        .filter_map(|member| {
            let name = member.child_by_field_name("name")?;
            Some((member, text_of(name, text)))
        })
        .collect();
    let method = |member: &(Node, &str)| member.0.kind() == "function_definition";
    // pytest skips a Test* class that has a constructor.
    let pytest = class.starts_with("Test")
        && !members
            .iter()
            .any(|member| method(member) && member.1 == "__init__");
    if !unittest && !pytest {
        return;
    }
    let joined = |classes: &[&str]| (!classes.is_empty()).then(|| classes.join("::"));
    runnables.push(Runnable {
        kind: RunnableKind::TestClass,
        name: class.to_owned(),
        class_name: joined(outer),
        row: node.start_position().row,
        end_row: node.end_position().row,
    });
    let chain: Vec<&str> = outer.iter().copied().chain([class]).collect();
    for member in members {
        if method(&member) {
            if member.1.starts_with("test") {
                runnables.push(Runnable {
                    kind: RunnableKind::TestMethod,
                    name: member.1.to_owned(),
                    class_name: joined(&chain),
                    row: member.0.start_position().row,
                    end_row: member.0.end_position().row,
                });
            }
        } else if member.0.kind() == "class_definition" {
            python_test_class(member.0, text, &chain, runnables);
        }
    }
}

fn python_runnables_in(tree: &Tree, text: &str) -> Vec<Runnable> {
    let mut runnables = Vec::new();
    let root = tree.root_node();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        let node = undecorated(child);
        let name = node
            .child_by_field_name("name")
            .map(|name| text_of(name, text));
        match (node.kind(), name) {
            // pytest's default `python_functions` and unittest's loader both
            // go by the bare prefix.
            ("function_definition", Some(name)) if name.starts_with("test") => {
                runnables.push(Runnable {
                    kind: RunnableKind::TestFunction,
                    name: name.to_owned(),
                    class_name: None,
                    row: node.start_position().row,
                    end_row: node.end_position().row,
                });
            }
            ("class_definition", Some(_)) => python_test_class(node, text, &[], &mut runnables),
            ("if_statement", _) => {
                let guard: String = node
                    .child_by_field_name("condition")
                    .map(|condition| text_of(condition, text))
                    .unwrap_or("")
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .map(|c| if c == '\'' { '"' } else { c })
                    .collect();
                if guard == "__name__==\"__main__\"" || guard == "\"__main__\"==__name__" {
                    runnables.push(Runnable {
                        kind: RunnableKind::Main,
                        name: "__main__".into(),
                        class_name: None,
                        row: node.start_position().row,
                        end_row: node.end_position().row,
                    });
                }
            }
            _ => {}
        }
    }
    runnables
}

/// Go's tests (`func TestXxx(`, where what follows `Test` is not a lower
/// case letter, as `go test` has it) and `func main()` of `package main`.
fn go_runnables_in(tree: &Tree, text: &str) -> Vec<Runnable> {
    let mut runnables = Vec::new();
    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut main_package = false;
    for child in root.named_children(&mut cursor) {
        match child.kind() {
            "package_clause" => {
                let mut inner = child.walk();
                main_package = child
                    .named_children(&mut inner)
                    .any(|name| text_of(name, text) == "main");
            }
            "function_declaration" => {
                let Some(name) = child.child_by_field_name("name") else {
                    continue;
                };
                let name = text_of(name, text);
                let test = name
                    .strip_prefix("Test")
                    .is_some_and(|rest| !rest.chars().next().is_some_and(char::is_lowercase));
                let kind = match name {
                    "main" if main_package => RunnableKind::GoMain,
                    _ if test => RunnableKind::GoTest,
                    _ => continue,
                };
                runnables.push(Runnable {
                    kind,
                    name: name.to_owned(),
                    class_name: None,
                    row: child.start_position().row,
                    end_row: child.end_position().row,
                });
            }
            _ => {}
        }
    }
    runnables
}

/// A title written out in the source: a string without escapes, or a
/// template with nothing to fill in. Any other title is only known when the
/// tests run, so no command could name it.
fn js_title(node: Node, text: &str) -> Option<String> {
    let whole = text_of(node, text);
    let inner = match node.kind() {
        "string" => whole.get(1..whole.len().checked_sub(1)?)?,
        "template_string" => {
            let mut cursor = node.walk();
            if node
                .named_children(&mut cursor)
                .any(|part| part.kind() == "template_substitution")
            {
                return None;
            }
            whole.get(1..whole.len().checked_sub(1)?)?
        }
        _ => return None,
    };
    (!inner.is_empty() && !inner.contains(['\\', '\n'])).then(|| inner.to_owned())
}

/// Whether a call is a test (`false`) or a suite (`true`) of the runners
/// that share these names: Vitest, Jest, Mocha and `node:test`. A modifier
/// that still runs the one test counts (`test.only`); `each` makes many
/// under titles of its own.
fn js_test_call(call: Node, text: &str) -> Option<bool> {
    let mut function = call.child_by_field_name("function")?;
    if function.kind() == "member_expression" {
        let property = text_of(function.child_by_field_name("property")?, text);
        if !matches!(property, "only" | "skip" | "concurrent" | "sequential") {
            return None;
        }
        function = function.child_by_field_name("object")?;
    }
    if function.kind() != "identifier" {
        return None;
    }
    match text_of(function, text) {
        "describe" | "suite" => Some(true),
        "test" | "it" => Some(false),
        _ => None,
    }
}

fn js_runnables_in(
    node: Node,
    text: &str,
    suites: &mut Vec<String>,
    runnables: &mut Vec<Runnable>,
    depth: usize,
) {
    // Deeper than any test file nests; a generated file may not be one.
    if depth > 120 {
        return;
    }
    if node.kind() == "call_expression"
        && let Some(suite) = js_test_call(node, text)
        && let Some(arguments) = node.child_by_field_name("arguments")
        && let Some(title) = arguments
            .named_child(0)
            .and_then(|first| js_title(first, text))
    {
        let around = suites.join(&JS_SUITE_SEPARATOR.to_string());
        runnables.push(Runnable {
            kind: match suite {
                true => RunnableKind::JsSuite,
                false => RunnableKind::JsTest,
            },
            name: title.clone(),
            class_name: (!suites.is_empty()).then_some(around),
            row: node.start_position().row,
            end_row: node.end_position().row,
        });
        // A test holds no tests; a suite's are named after it.
        if suite {
            suites.push(title);
            js_runnables_in(arguments, text, suites, runnables, depth + 1);
            suites.pop();
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        js_runnables_in(child, text, suites, runnables, depth + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_runnables_are_its_tests_and_the_main_of_a_main_package() {
        let text = "package main\n\nimport \"testing\"\n\nfunc main() {\n}\n\nfunc TestPost(t *testing.T) {\n}\n\nfunc Testify() {}\n\nfunc Test_under(t *testing.T) {}\n\nfunc (s *Suite) TestMethod() {}\n\nfunc helper() {}\n";
        let found: Vec<_> = runnables("x/main_test.go", text)
            .into_iter()
            .map(|r| (r.kind, r.name, r.row, r.end_row))
            .collect();
        assert_eq!(
            found,
            [
                (RunnableKind::GoMain, "main".to_string(), 4, 5),
                (RunnableKind::GoTest, "TestPost".to_string(), 7, 8),
                (RunnableKind::GoTest, "Test_under".to_string(), 12, 12),
            ]
        );
        // `main` of a library package starts nothing.
        let library = "package api\n\nfunc main() {}\n";
        assert!(runnables("x/api.go", library).is_empty());
    }

    #[test]
    fn js_runnables_are_the_tests_and_suites_with_written_out_titles() {
        let text = "import { describe, it, test } from 'vitest';\n\ntest('top level', () => {});\n\ndescribe('math', () => {\n  describe(`add`, function () {\n    it('adds (2 + 3)', async () => {\n      helper('not a test', () => {});\n    });\n    it.only(\"only this\", () => {});\n    it.each([1, 2])('case %i', () => {});\n    it(`computed ${name}`, () => {});\n    it(title, () => {});\n  });\n  test.skip('skipped', () => {});\n});\n";
        let separator = JS_SUITE_SEPARATOR.to_string();
        let found: Vec<_> = runnables("src/math.test.ts", text)
            .into_iter()
            .map(|r| (r.kind, r.name, r.class_name, r.row))
            .collect();
        let inner = Some(format!("math{separator}add"));
        assert_eq!(
            found,
            [
                (RunnableKind::JsTest, "top level".to_string(), None, 2),
                (RunnableKind::JsSuite, "math".to_string(), None, 4),
                (
                    RunnableKind::JsSuite,
                    "add".to_string(),
                    Some("math".to_string()),
                    5
                ),
                (
                    RunnableKind::JsTest,
                    "adds (2 + 3)".to_string(),
                    inner.clone(),
                    6
                ),
                (RunnableKind::JsTest, "only this".to_string(), inner, 9),
                (
                    RunnableKind::JsTest,
                    "skipped".to_string(),
                    Some("math".to_string()),
                    14
                ),
            ]
        );
        assert_eq!(runnables("src/math.test.jsx", text).len(), 6);
        assert!(runnables("notes.md", text).is_empty());
    }

    fn names(symbols: &[Symbol]) -> Vec<(&str, SymbolKind, usize)> {
        symbols
            .iter()
            .map(|symbol| (symbol.name.as_str(), symbol.kind, symbol.depth))
            .collect()
    }

    const PYTHON: &str = r#"import unittest

def helper():
    def inner():
        return 1
    return inner

class Shape:
    def __init__(self):
        self.sides = 0

    @property
    def area(self):
        return 0

def test_top_level():
    assert helper()

async def test_async():
    pass

class TestShape:
    def test_area(self):
        assert Shape().area == 0

    def helper(self):
        pass

    @staticmethod
    def test_static():
        pass

class TestWithInit:
    def __init__(self):
        pass

    def test_ignored(self):
        pass

class Legacy(unittest.TestCase):
    def setUp(self):
        pass

    def testOld(self):
        pass

if __name__ == '__main__':
    unittest.main()
"#;

    #[test]
    fn python_outline_nests_functions_and_methods() {
        let symbols = outline("shape.py", PYTHON);
        use SymbolKind::*;
        assert_eq!(
            &names(&symbols)[..6],
            [
                ("helper", Function, 0),
                ("inner", Function, 1),
                ("Shape", Class, 0),
                ("__init__", Method, 1),
                ("area", Method, 1),
                ("test_top_level", Function, 0),
            ]
        );
        let area = &symbols[4];
        assert_eq!(&PYTHON[area.name_range.clone()], "area");
        assert_eq!(area.row, 12, "the def line, below its decorator");
        let inside = PYTHON.find("return 0").unwrap();
        let chain: Vec<_> = chain_at(&symbols, inside)
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect();
        assert_eq!(chain, ["Shape", "area"]);
        assert!(chain_at(&symbols, 0).is_empty());
        let chain = enclosing("shape.py", PYTHON, PYTHON.find("return 1").unwrap());
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[1].name, "inner");
    }

    #[test]
    fn python_runnables_follow_pytest_and_unittest_rules() {
        let found: Vec<_> = python_runnables(PYTHON)
            .into_iter()
            .map(|r| (r.kind, r.name, r.class_name, r.row))
            .collect();
        use RunnableKind::*;
        let row = |needle: &str| PYTHON[..PYTHON.find(needle).unwrap()].matches('\n').count();
        let class = |name: &str| Some(name.to_owned());
        assert_eq!(
            found,
            [
                (
                    TestFunction,
                    "test_top_level".into(),
                    None,
                    row("def test_top_level")
                ),
                (
                    TestFunction,
                    "test_async".into(),
                    None,
                    row("async def test_async")
                ),
                (TestClass, "TestShape".into(), None, row("class TestShape")),
                (
                    TestMethod,
                    "test_area".into(),
                    class("TestShape"),
                    row("def test_area")
                ),
                (
                    TestMethod,
                    "test_static".into(),
                    class("TestShape"),
                    row("def test_static")
                ),
                (TestClass, "Legacy".into(), None, row("class Legacy")),
                (
                    TestMethod,
                    "testOld".into(),
                    class("Legacy"),
                    row("def testOld")
                ),
                (Main, "__main__".into(), None, row("if __name__")),
            ]
        );
    }

    #[test]
    fn python_runnables_take_the_bare_prefix_and_nested_test_classes() {
        let text = "def testplain():\n    pass\n\nclass TestOuter:\n    def testcamel(self):\n        pass\n\n    class TestInner:\n        def test_deep(self):\n            pass\n\n    class Helper:\n        def test_not_collected(self):\n            pass\n";
        let found: Vec<_> = python_runnables(text)
            .into_iter()
            .map(|r| (r.kind, r.name, r.class_name))
            .collect();
        use RunnableKind::*;
        let class = |name: &str| Some(name.to_owned());
        assert_eq!(
            found,
            [
                (TestFunction, "testplain".into(), None),
                (TestClass, "TestOuter".into(), None),
                (TestMethod, "testcamel".into(), class("TestOuter")),
                (TestClass, "TestInner".into(), class("TestOuter")),
                (
                    TestMethod,
                    "test_deep".into(),
                    class("TestOuter::TestInner")
                ),
            ]
        );
    }

    #[test]
    fn outlines_cover_the_other_grammars() {
        use SymbolKind::*;
        let ts = "export class Api {\n  get(id: string) { return id }\n}\n\
                  interface Shape { area(): number }\n\
                  const handler = async (event: Event) => {}\n\
                  function main() {}\n";
        assert_eq!(
            names(&outline("api.ts", ts)),
            [
                ("Api", Class, 0),
                ("get", Method, 1),
                ("Shape", Interface, 0),
                ("handler", Function, 0),
                ("main", Function, 0),
            ]
        );
        let rust = "mod net {\n    struct Peer;\n    impl Peer {\n        fn dial(&self) {}\n    }\n}\nfn main() {}\n";
        assert_eq!(
            names(&outline("net.rs", rust)),
            [
                ("net", Module, 0),
                ("Peer", Struct, 1),
                ("Peer", Impl, 1),
                ("dial", Method, 2),
                ("main", Function, 0),
            ]
        );
        let go = "package main\n\ntype Server struct{}\n\nfunc (s *Server) Serve() {}\n\nfunc main() {}\n";
        assert_eq!(
            names(&outline("main.go", go)),
            [
                ("Server", Struct, 0),
                ("Serve", Method, 0),
                ("main", Function, 0)
            ]
        );
        let c = "struct point { int x; };\nstatic int *origin(void) { return 0; }\n";
        assert_eq!(
            names(&outline("point.c", c)),
            [("point", Struct, 0), ("origin", Function, 0)]
        );
        assert!(outline("notes.txt", "class A:\n    pass\n").is_empty());
        assert!(outline("data.json", "{\"class\": 1}").is_empty());
    }
}
