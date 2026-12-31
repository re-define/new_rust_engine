//! Inspect Rust tokens without expanding macros or dropping inactive platforms.
//! A snapshot keeps only facts, never spans or compiler token streams.
use anyhow::Result;
use proc_macro2::{Delimiter, Group, TokenStream, TokenTree as Token};

#[derive(Default)]
pub(super) struct Facts {
    pub allow: Vec<usize>,
    pub env: Vec<(usize, Option<String>)>,
    pub tests: Vec<Test>,
    pub ignore: Vec<usize>,
    pub vulkan: Vec<(usize, Option<usize>)>,
    pub shader_targets: Vec<String>,
    pub test_shaders: Vec<String>,
}

pub(super) struct Test {
    pub line: usize,
    pub name: String,
    pub ignore: Option<usize>,
}

#[derive(Default)]
struct Attributes {
    test: Option<usize>,
    ignore: Option<usize>,
    test_only: bool,
    owner: Option<usize>,
}

fn punct(token: &Token, ch: char) -> bool {
    matches!(token, Token::Punct(p) if p.as_char() == ch)
}

fn attributes(tokens: &[Token], conditional: bool, attrs: &mut Attributes, facts: &mut Facts) {
    let [Token::Ident(name), rest @ ..] = tokens else {
        return;
    };
    let line = name.span().start().line;
    if name == "test" {
        attrs.test = Some(line);
    } else if name == "ignore" {
        facts.ignore.push(line);
        if !conditional {
            attrs.ignore = Some(facts.ignore.len() - 1);
        }
    } else if name == "allow" {
        facts.allow.push(line);
    } else if let [Token::Group(args), ..] = rest {
        if name == "cfg_attr" {
            let args: Vec<_> = args.stream().into_iter().collect();
            for attr in args.split(|t| punct(t, ',')).skip(1) {
                attributes(attr, true, attrs, facts);
            }
        } else if name == "cfg" {
            attrs.test_only |= args
                .stream()
                .into_iter()
                .any(|t| matches!(t, Token::Ident(i) if i == "test"));
        }
    }
}

// Only a complete literal first argument qualifies. Whitespace, comments,
// trailing commas, and the custom error message of env! do not affect it.
fn env_key(args: &Group) -> Option<String> {
    let mut tokens = args.stream().into_iter();
    let Token::Literal(key) = tokens.next()? else {
        return None;
    };
    if tokens.next().is_some_and(|t| !punct(&t, ',')) {
        return None;
    }
    let raw = key.to_string();
    let literal = raw
        .strip_prefix('r')
        .map_or(raw.as_str(), |s| s.trim_matches('#'));
    Some(literal.strip_prefix('"')?.strip_suffix('"')?.to_owned())
}

fn inspect(stream: TokenStream, test_scope: bool, owner: Option<usize>, facts: &mut Facts) {
    let tokens: Vec<_> = stream.into_iter().collect();
    let mut attrs = Attributes::default();
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        let rest = &tokens[index + 1..];
        index += 1;
        if punct(token, '#') {
            let inner = usize::from(rest.first().is_some_and(|t| punct(t, '!')));
            if let Some(Token::Group(group)) = rest.get(inner)
                && group.delimiter() == Delimiter::Bracket
            {
                let body: Vec<_> = group.stream().into_iter().collect();
                attributes(&body, false, &mut attrs, facts);
                index += inner + 1;
                inspect(group.stream(), test_scope, owner, facts);
            }
            continue;
        }
        if let Token::Group(group) = token {
            let body = group.delimiter() == Delimiter::Brace;
            inspect(
                group.stream(),
                test_scope || (body && (attrs.test.is_some() || attrs.test_only)),
                attrs.owner.or(owner),
                facts,
            );
            if body {
                attrs = Attributes::default();
            }
        } else if punct(token, ';') {
            attrs = Attributes::default();
        } else if let Token::Ident(word) = token {
            let line = word.span().start().line;
            if word == "fn"
                && let Some(test) = attrs.test
                && let Some(Token::Ident(name)) = rest.first()
            {
                attrs.owner = Some(facts.tests.len());
                facts.tests.push(Test {
                    line: test,
                    name: name.to_string(),
                    ignore: attrs.ignore,
                });
            } else if (word == "env" || word == "option_env")
                && let [bang, Token::Group(args), ..] = rest
                && punct(bang, '!')
            {
                facts.env.push((line, env_key(args)));
            } else if let [a, b, Token::Ident(method), Token::Group(args), ..] = rest
                && punct(a, ':')
                && punct(b, ':')
                && args.delimiter() == Delimiter::Parenthesis
            {
                if word == "env" && (method == "var" || method == "var_os") {
                    facts.env.push((line, env_key(args)));
                } else if test_scope && word == "VulkanDevice" && method == "new" {
                    facts.vulkan.push((line, owner));
                } else {
                    // Follow actual compiler calls. Path-like diagnostics and comments
                    // must not keep otherwise unreachable shaders alive.
                    let (entries, index) = if word == "ShaderTarget" {
                        let index = if method == "cs" {
                            0
                        } else if method == "cs_entry" || method == "raster" {
                            2
                        } else {
                            continue;
                        };
                        (&mut facts.shader_targets, index)
                    } else if test_scope
                        && word == "engine_shader_build"
                        && method == "compile_test_compute"
                    {
                        (&mut facts.test_shaders, 0)
                    } else {
                        continue;
                    };
                    if let Some(Token::Literal(path)) = args.stream().into_iter().nth(index) {
                        entries.push(format!("{}.slang", path.to_string().trim_matches('"')));
                    }
                }
            }
        }
    }
}

pub(super) fn scan(src: &str, test_file: bool) -> Result<Facts> {
    let mut facts = Facts::default();
    if [
        "allow",
        "env",
        "test",
        "ignore",
        "VulkanDevice",
        "ShaderTarget",
        "compile_test_compute",
    ]
    .iter()
    .any(|s| src.contains(s))
    {
        let tokens = src
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid Rust tokens: {e}"))?;
        inspect(tokens, test_file, None, &mut facts);
    }
    Ok(facts)
}
