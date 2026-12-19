//! V48: the pins' tables upgrade cleanly from V47.
use super::*;

#[test]
fn v47_upgrades_with_the_pins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pins.db");
    {
        let mut c = rusqlite::Connection::open(&path).unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        crate::store::migrate(&mut c, 47).unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert!(s.pins().unwrap().pins.is_empty());
    assert_eq!(count(&s, "pin_presses"), 0);
}
