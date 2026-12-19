//! KDL input handling for the manifest.
//!
//! kdl v2 reserves `true`/`false` and reads a bare `name=value` as a node
//! property, neither of which is how the manifest is written, so the text is
//! rewritten and checked before it reaches the deserializer. The visitors adapt
//! the value shapes kdl produces where plain serde would reject them.
//!
//! Nothing here knows the manifest types: this is the kdl-facing edge of
//! [`super`], kept out of the schema so the schema reads as data.

use super::Error;
use std::borrow::Cow;

/***********************************************************************/

/// KDL identifier characters, including `#` so `#true` stays one token.
fn token_char(c: char) -> bool {
  !(c.is_whitespace()
    || matches!(
      c,
      '\\' | '/' | '(' | ')' | '{' | '}' | '[' | ']' | ';' | '"' | '='
    ))
}

/// Rewrite bare `true`/`false` values to KDL v2 keywords.
///
/// KDL v2 reserves those words (`#true`/`#false` are the keywords), so writing
/// `symlink_binaries true` is a syntax error even though bare identifiers are
/// the norm everywhere else in the manifest. This rewrite runs before parsing
/// and skips strings and comments; a `true` inside either is left untouched.
pub(super) fn normalize_bare_bools(input: &str) -> Cow<'_, str> {
  if !input.contains("true") && !input.contains("false") {
    return Cow::Borrowed(input);
  }

  let chars: Vec<char> = input.chars().collect();
  let mut out = String::with_capacity(input.len() + 8);
  let mut i = 0;
  while i < chars.len() {
    let c = chars[i];

    if c == '/' && chars.get(i + 1) == Some(&'/') {
      while i < chars.len() && chars[i] != '\n' {
        out.push(chars[i]);
        i += 1;
      }
      continue;
    }

    if c == '/' && chars.get(i + 1) == Some(&'*') {
      let mut depth = 0;
      while i < chars.len() {
        match (chars[i], chars.get(i + 1)) {
          ('/', Some('*')) => {
            depth += 1;
            out.push('/');
            out.push('*');
            i += 2;
          }

          ('*', Some('/')) => {
            depth -= 1;
            out.push('*');
            out.push('/');
            i += 2;
            if depth == 0 {
              break;
            }
          }

          (c, _) => {
            out.push(c);
            i += 1;
          }
        }
      }

      continue;
    }

    if c == '#' {
      let hashes = chars[i..].iter().take_while(|&&c| c == '#').count();
      if chars.get(i + hashes) == Some(&'"') {
        for _ in 0..=hashes {
          out.push(chars[i]);
          i += 1;
        }

        while i < chars.len() {
          if chars[i] == '"'
            && chars[i + 1..]
              .iter()
              .take(hashes)
              .filter(|&&c| c == '#')
              .count()
              == hashes
          {
            for _ in 0..=hashes {
              out.push(chars[i]);
              i += 1;
            }

            break;
          }

          out.push(chars[i]);
          i += 1;
        }

        continue;
      }
    }

    if c == '"' {
      let triple =
        chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"');
      for _ in 0..if triple { 3 } else { 1 } {
        out.push('"');
        i += 1;
      }

      while i < chars.len() {
        if chars[i] == '\\' {
          out.push('\\');
          i += 1;
          if let Some(&c) = chars.get(i) {
            out.push(c);
            i += 1;
          }
        } else if chars[i] == '"'
          && (!triple
            || (chars.get(i + 1) == Some(&'"')
              && chars.get(i + 2) == Some(&'"')))
        {
          for _ in 0..if triple { 3 } else { 1 } {
            out.push('"');
            i += 1;
          }

          break;
        } else {
          out.push(chars[i]);
          i += 1;
        }
      }

      continue;
    }

    if token_char(c) {
      let start = i;
      while i < chars.len() && token_char(chars[i]) {
        i += 1;
      }

      let token: String = chars[start..i].iter().collect();
      if token == "true" || token == "false" {
        out.push('#');
      }

      out.push_str(&token);
      continue;
    }

    out.push(c);
    i += 1;
  }

  Cow::Owned(out)
}

/// Node names whose arguments are flags or paths. A `name=value` argument under
/// one of these is parsed by KDL as a node property and never reaches the field,
/// so reject it with a quoting hint instead of dropping it silently. This is how
/// `-DFOO=1` and `-fsanitize=address` were vanishing.
const VALUE_NODES: &[&str] = &["c_flags", "ld_flags", "include", "src"];

pub(super) fn reject_unquoted_eq_flags(input: &str) -> Result<(), Error> {
  fn walk(node: &kdl::KdlNode, bad: &mut Vec<String>) {
    if VALUE_NODES.contains(&node.name().value()) {
      for entry in node.entries() {
        if let Some(name) = entry.name() {
          let value = entry
            .value()
            .as_string()
            .map(str::to_string)
            .unwrap_or_else(|| entry.value().to_string());

          let item = format!("{}={}", name.value(), value);
          bad.push(format!(
            "`{item}` is parsed as a KDL property and dropped; quote it as `\"{item}\"`"
          ));
        }
      }
    }

    if let Some(children) = node.children() {
      for child in children.nodes() {
        walk(child, bad);
      }
    }
  }

  // A syntax error is reported by the deserialize step; only inspect valid docs.
  let Ok(doc) = input.parse::<kdl::KdlDocument>() else {
    return Ok(());
  };

  let mut bad = Vec::new();
  for node in doc.nodes() {
    walk(node, &mut bad);
  }

  if let Some(first) = bad.into_iter().next() {
    return Err(Error::Validate(miette::miette!("{first}")));
  }

  Ok(())
}

/// Accept a bool written as `#true`/`#false` (KDL v2) or `"true"`/`"false"`.
pub(super) fn de_kdl_bool<'de, D>(d: D) -> Result<Option<bool>, D::Error>
where
  D: serde::Deserializer<'de>,
{
  struct Bool;
  impl<'de> serde::de::Visitor<'de> for Bool {
    type Value = Option<bool>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
      f.write_str("`#true`/`#false` or `\"true\"`/`\"false\"`")
    }

    fn visit_bool<E: serde::de::Error>(
      self,
      v: bool,
    ) -> Result<Self::Value, E> {
      Ok(Some(v))
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
      match v {
        "true" => Ok(Some(true)),
        "false" => Ok(Some(false)),
        other => Err(E::custom(format!("expected true/false, got {other:?}"))),
      }
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
      Ok(None)
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
      Ok(None)
    }

    fn visit_some<D2: serde::Deserializer<'de>>(
      self,
      d: D2,
    ) -> Result<Self::Value, D2::Error> {
      d.deserialize_any(Bool)
    }
  }

  d.deserialize_option(Bool)
}

/// Accept a node argument as either a single string or a list of them. Needed
/// inside the untagged [`super::GeneratePc`], where kdl's buffered form flattens a lone
/// argument to a scalar that `Vec<String>` rejects.
pub(super) fn de_string_list<'de, D>(
  d: D,
) -> Result<Option<Vec<String>>, D::Error>
where
  D: serde::Deserializer<'de>,
{
  struct V;
  impl<'de> serde::de::Visitor<'de> for V {
    type Value = Option<Vec<String>>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
      f.write_str("A string or a list of strings")
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
      Ok(Some(vec![v.to_string()]))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(
      self,
      mut seq: A,
    ) -> Result<Self::Value, A::Error> {
      let mut out = Vec::new();
      while let Some(s) = seq.next_element::<String>()? {
        out.push(s);
      }

      Ok(Some(out))
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
      Ok(None)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
      Ok(None)
    }

    fn visit_some<D2: serde::Deserializer<'de>>(
      self,
      d: D2,
    ) -> Result<Self::Value, D2::Error> {
      d.deserialize_any(V)
    }
  }

  d.deserialize_option(V)
}
