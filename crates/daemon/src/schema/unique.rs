//! The daemon's own `uniqueItems`, linear in the array whatever its items.
//!
//! jsonschema hashes a number by its f64 bits but compares integers exactly, so the thousands of
//! distinct integers near 2^64 that round to one f64 share a hash. An array of pairs of them makes
//! every insert compare with every item before it: quadratic, about 17 s on 4 MiB. Here an
//! integral number hashes by its exact value, so equal numbers hash alike and distinct ones apart.
//! The hash is keyed per validator, so a bridge can't choose items that collide. Equality is the
//! crate's own, so what counts as a repeat doesn't change.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};

use jsonschema::{Keyword, ValidationError};
use jsonschema_value::cmp::equal;
use serde_json::{Number, Value};
use std::sync::Arc;

/// Builds the keyword for `uniqueItems: <value>`, failing into `slot`; jsonschema's meta-schema
/// has checked it is a boolean.
pub fn factory(
    value: &Value,
    slot: Arc<super::Slot>,
) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'_>> {
    Ok(Box::new(UniqueItems {
        on: value.as_bool() == Some(true),
        keys: RandomState::new(),
        slot,
    }))
}

struct UniqueItems {
    on: bool,
    keys: RandomState,
    slot: Arc<super::Slot>,
}

impl<'i> Keyword<'i> for UniqueItems {
    fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        match self.first_repeat(instance) {
            None => Ok(()),
            Some((i, j)) => self
                .slot
                .fail(instance, format!("items [{i}] and [{j}] are equal")),
        }
    }

    fn is_valid(&self, instance: &'i Value) -> bool {
        self.first_repeat(instance).is_none()
    }
}

impl UniqueItems {
    /// The first item equal to one before it, and that one.
    fn first_repeat(&self, instance: &Value) -> Option<(usize, usize)> {
        let Value::Array(items) = instance else {
            return None;
        };
        if !self.on || items.len() < 2 {
            return None;
        }
        first_repeat_by(items, |item| hash(&self.keys, item))
    }
}

/// The first item of `items` equal to one before it, and that one, telling items apart first by
/// `hash`, under which equal items must hash alike.
fn first_repeat_by(items: &[Value], hash: impl Fn(&Value) -> u64) -> Option<(usize, usize)> {
    // The first item of each hash; the others of a hash only when two differ, which the keyed
    // hash makes rare.
    let mut first: HashMap<u64, usize, Keyed> =
        HashMap::with_capacity_and_hasher(items.len(), Keyed);
    let mut more: HashMap<u64, Vec<usize>, Keyed> = HashMap::default();
    for (j, item) in items.iter().enumerate() {
        let hash = hash(item);
        let i = *first.entry(hash).or_insert(j);
        if i == j {
            continue;
        }
        if equal(&items[i], item) {
            return Some((i, j));
        }
        let others = more.entry(hash).or_default();
        if let Some(&i) = others.iter().find(|&&i| equal(&items[i], item)) {
            return Some((i, j));
        }
        others.push(j);
    }
    None
}

/// The tables' hasher: their keys are already keyed hashes, so it passes them through.
#[derive(Clone, Copy, Default)]
struct Keyed;

impl BuildHasher for Keyed {
    type Hasher = Through;

    fn build_hasher(&self) -> Through {
        Through(0)
    }
}

struct Through(u64);

impl Hasher for Through {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        // Only `u64` keys come here; any other input is folded in, still correct.
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

/// `value`'s keyed hash: equal values (by [`equal`]) hash alike.
fn hash(keys: &RandomState, value: &Value) -> u64 {
    let mut hasher = keys.build_hasher();
    feed(keys, value, &mut hasher);
    hasher.finish()
}

fn feed(keys: &RandomState, value: &Value, hasher: &mut impl Hasher) {
    match value {
        Value::Null => hasher.write_u8(0),
        Value::Bool(b) => {
            hasher.write_u8(1);
            b.hash(hasher);
        }
        Value::Number(n) => {
            hasher.write_u8(2);
            match number(n) {
                Exact::Integer(i) => {
                    hasher.write_u8(0);
                    hasher.write_i128(i);
                }
                Exact::Bits(bits) => {
                    hasher.write_u8(1);
                    hasher.write_u64(bits);
                }
            }
        }
        Value::String(s) => {
            hasher.write_u8(3);
            s.hash(hasher);
        }
        Value::Array(items) => {
            hasher.write_u8(4);
            hasher.write_usize(items.len());
            for item in items {
                feed(keys, item, hasher);
            }
        }
        Value::Object(members) => {
            // Equal objects may list their members in any order: a sum doesn't see it.
            hasher.write_u8(5);
            hasher.write_usize(members.len());
            let sum = members.iter().fold(0u64, |sum, (name, member)| {
                let mut one = keys.build_hasher();
                name.hash(&mut one);
                feed(keys, member, &mut one);
                sum.wrapping_add(one.finish())
            });
            hasher.write_u64(sum);
        }
    }
}

/// What identifies a number for equality: an integral one by its exact value (`1`, `1.0`, `1e0`
/// and `-0` alike, and an integral f64 like the u64 it equals), any other by its bits.
enum Exact {
    Integer(i128),
    Bits(u64),
}

fn number(n: &Number) -> Exact {
    if let Some(u) = n.as_u64() {
        return Exact::Integer(i128::from(u));
    }
    if let Some(i) = n.as_i64() {
        return Exact::Integer(i128::from(i));
    }
    let f = n.as_f64().unwrap_or(f64::NAN);
    // Every integral f64 below 2^127 converts exactly; past it none equals an integer here.
    if f.fract() == 0.0 && f.abs() < 2f64.powi(127) {
        #[allow(clippy::cast_possible_truncation)]
        return Exact::Integer(f as i128);
    }
    Exact::Bits(f.to_bits())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repeat(items: Value) -> Option<(usize, usize)> {
        UniqueItems {
            on: true,
            keys: RandomState::new(),
            slot: Arc::default(),
        }
        .first_repeat(&items)
    }

    #[test]
    fn equal_items_are_found_as_the_crate_finds_them() {
        let near = 18_446_744_073_709_549_568u64;
        for (items, want) in [
            (json!([1, 1.0]), Some((0, 1))),
            (json!([1, 2, 1e0]), Some((0, 2))),
            (json!([0, -0.0]), Some((0, 1))),
            (json!([-1, -1.0]), Some((0, 1))),
            (json!([1.5, 1.50]), Some((0, 1))),
            (json!([near, near - 1, near + 1]), None),
            (json!([near, 18_446_744_073_709_549_568.0]), Some((0, 1))),
            (json!([1e300, 1e300]), Some((0, 1))),
            (
                json!([{"a": 1, "b": [1]}, {"b": [1.0], "a": 1}]),
                Some((0, 1)),
            ),
            (json!([[1, 2], [2, 1]]), None),
            (json!(["1", 1, true, null, [], {}]), None),
            (json!([null, null]), Some((0, 1))),
            (json!([]), None),
            (json!("not an array"), None),
        ] {
            assert_eq!(repeat(items.clone()), want, "{items}");
            // The crate's own check agrees.
            if let Some(items) = items.as_array() {
                assert_eq!(
                    jsonschema_value::unique::is_unique(items),
                    want.is_none(),
                    "the crate: {items:?}"
                );
            }
        }
    }

    #[test]
    fn items_whose_hashes_collide_are_still_told_apart() {
        // A hash that sends every item to one of two buckets, so most items share a hash with
        // others that differ.
        let parity = |item: &Value| item.as_u64().map_or(2, |n| n % 2);
        let items: Vec<Value> = (0..20).map(|n| json!(n)).collect();
        assert_eq!(first_repeat_by(&items, parity), None);
        assert_eq!(first_repeat_by(&items, |_| 0), None);
        let mut again = items.clone();
        again.push(json!(13));
        assert_eq!(first_repeat_by(&again, parity), Some((13, 20)));
        assert_eq!(first_repeat_by(&again, |_| 0), Some((13, 20)));
        again.push(json!(4));
        assert_eq!(first_repeat_by(&again, |_| 7), Some((13, 20)));
    }
}
