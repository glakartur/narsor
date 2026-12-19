//! Reading workflow source text with a bound on its expanded size.
//!
//! A YAML alias (`*name`) repeats the value of its anchor, and
//! deserialization copies it each time. `serde_yaml` limits how many aliases
//! it follows, but not how much they copy: a text of some kilobytes can
//! repeat one long string thousands of times and take gigabytes of memory.
//! A limit on the text's length does not prevent that, so the expanded
//! document is measured first, without keeping any of it.

use std::fmt;

use serde::de::{
    DeserializeSeed, Deserializer, EnumAccess, Error, MapAccess, SeqAccess, VariantAccess, Visitor,
};

use super::schema::WorkflowFile;

/// The largest workflow definition with every alias expanded: one for each
/// value and key, plus the bytes of each string. A definition is some tens
/// of kilobytes.
const MAX_EXPANDED_SIZE: usize = 1024 * 1024;

/// Deserializes workflow source, refusing a text that aliases expand over
/// [`MAX_EXPANDED_SIZE`].
pub(super) fn parse(yaml: &str) -> Result<WorkflowFile, serde_yaml::Error> {
    let mut remaining = MAX_EXPANDED_SIZE;
    Measure {
        remaining: &mut remaining,
    }
    .deserialize(serde_yaml::Deserializer::from_str(yaml))?;
    serde_yaml::from_str(yaml)
}

/// Walks one value and takes its size from `remaining`; keeps nothing.
struct Measure<'a> {
    remaining: &'a mut usize,
}

impl Measure<'_> {
    fn nested(&mut self) -> Measure<'_> {
        Measure {
            remaining: self.remaining,
        }
    }

    fn take<E: Error>(&mut self, size: usize) -> Result<(), E> {
        *self.remaining = self.remaining.checked_sub(size).ok_or_else(|| {
            E::custom(format_args!(
                "the definition is too large: over {MAX_EXPANDED_SIZE} bytes with its aliases \
                 expanded"
            ))
        })?;
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for Measure<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Measure<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a YAML value")
    }

    fn visit_unit<E: Error>(mut self) -> Result<(), E> {
        self.take(1)
    }

    fn visit_bool<E: Error>(mut self, _: bool) -> Result<(), E> {
        self.take(1)
    }

    fn visit_i64<E: Error>(mut self, _: i64) -> Result<(), E> {
        self.take(1)
    }

    fn visit_i128<E: Error>(mut self, _: i128) -> Result<(), E> {
        self.take(1)
    }

    fn visit_u64<E: Error>(mut self, _: u64) -> Result<(), E> {
        self.take(1)
    }

    fn visit_u128<E: Error>(mut self, _: u128) -> Result<(), E> {
        self.take(1)
    }

    fn visit_f64<E: Error>(mut self, _: f64) -> Result<(), E> {
        self.take(1)
    }

    fn visit_str<E: Error>(mut self, text: &str) -> Result<(), E> {
        self.take(1 + text.len())
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut items: A) -> Result<(), A::Error> {
        self.take(1)?;
        while items.next_element_seed(self.nested())?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut entries: A) -> Result<(), A::Error> {
        self.take(1)?;
        while entries.next_key_seed(self.nested())?.is_some() {
            entries.next_value_seed(self.nested())?;
        }
        Ok(())
    }

    /// A value with a YAML tag (`!name value`).
    fn visit_enum<A: EnumAccess<'de>>(mut self, tagged: A) -> Result<(), A::Error> {
        let ((), value) = tagged.variant_seed(self.nested())?;
        value.newtype_variant_seed(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_inputs(inputs: &str) -> String {
        format!(
            "schema: v2\nname: w\nversion: 1\ninputs:\n{inputs}\nstates:\n  s: {{ initial: true }}\n"
        )
    }

    #[test]
    fn aliases_that_expand_to_a_huge_document_are_refused() {
        let aliases = |count| vec!["*a"; count].join(", ");
        let long_string = format!(
            "  - {{ name: a, default: &a {} }}\n  - {{ name: b, default: [{}] }}",
            "x".repeat(50_000),
            aliases(1_000)
        );
        let many_values = format!(
            "  - {{ name: a, default: &a [{}] }}\n  - {{ name: b, default: [{}] }}",
            vec!["1"; 5_000].join(", "),
            aliases(1_000)
        );
        let tagged = long_string.replace("default: [", "default: !tag [");

        for source in [long_string, many_values, tagged] {
            let error = parse(&with_inputs(&source)).expect_err("too large");
            assert!(error.to_string().contains("too large"), "{error}");
        }
    }

    #[test]
    fn a_definition_may_repeat_values_with_aliases() {
        let file = parse(&with_inputs(
            "  - { name: a, default: &a [x, 1, 1.5, null, true] }\n  - { name: b, default: *a }\n  - { name: c, default: *a }",
        ))
        .expect("a definition of ordinary size");

        assert_eq!(file.inputs[0].default, file.inputs[2].default);
        assert!(file.inputs[2].default.is_some());
    }
}
