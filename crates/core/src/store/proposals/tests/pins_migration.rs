//! V48: the pins' tables up and down.
use super::*;

#[test]
fn v47_upgrades_and_downgrades_with_the_pins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pins.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V48)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 47);
    let old = dump(&s);
    drop(s);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert!(s.pins().unwrap().pins.is_empty());
    assert_eq!(count(&s, "pin_presses"), 0);
    s.connection()
        .execute_batch(wire_migration::UNDO_V48)
        .unwrap();
    assert_eq!(dump(&s), old);
}
