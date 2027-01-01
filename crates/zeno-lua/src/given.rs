//! How Rust reads a table that a plugin gave.
//!
//! What Zeno gives a plugin to read, such as `view.fields` and `zeno.config`, is an empty table whose
//! metatable looks the values up. A plugin may hand one on wherever a table is taken, so a table is
//! read only through [`GivenTable`], and `clippy.toml` refuses mlua's own ways of reading one raw.

use mlua::table::{TablePairs, TableSequence};
use mlua::{FromLua, IntoLua, LightUserData, Lua, Table, Value};

/// The prelude keeps this key private, so a read-only table is read without calling a metamethod.
pub(crate) fn readonly_source() -> LightUserData {
    static KEY: u8 = 0;
    LightUserData(std::ptr::from_ref(&KEY).cast_mut().cast())
}

/// A table to read: the one that a read-only table shows, or the very one that was given.
pub(crate) struct GivenTable(Table);

#[allow(clippy::disallowed_methods, reason = "the one place that reads a table raw")]
impl GivenTable {
    pub(crate) fn of(table: &Table) -> GivenTable {
        let shown = table
            .metatable()
            .and_then(|meta| meta.raw_get::<Option<Table>>(readonly_source()).ok().flatten());
        GivenTable(shown.unwrap_or_else(|| table.clone()))
    }

    pub(crate) fn get<V: FromLua>(&self, key: impl IntoLua) -> mlua::Result<V> {
        self.0.raw_get(key)
    }

    pub(crate) fn len(&self) -> usize {
        self.0.raw_len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn pairs<K: FromLua, V: FromLua>(&self) -> TablePairs<'_, K, V> {
        self.0.pairs()
    }

    /// The values from 1 to the first that is nil.
    pub(crate) fn items<V: FromLua>(&self) -> TableSequence<'_, V> {
        self.0.sequence_values()
    }

    /// Whether the table's metatable has `tag` set to true.
    pub(crate) fn is_tagged(&self, tag: &str) -> bool {
        self.0.metatable().is_some_and(|meta| meta.raw_get(tag).unwrap_or(false))
    }
}

impl FromLua for GivenTable {
    fn from_lua(value: Value, lua: &Lua) -> mlua::Result<GivenTable> {
        Table::from_lua(value, lua).map(|table| GivenTable::of(&table))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_only_table_reads_as_the_one_it_shows() {
        let lua = Lua::new();
        let held: Table = lua.load("return { 'a', 'b', name = 'c' }").eval().unwrap();
        let read_only = lua.create_table().unwrap();
        let meta = lua.create_table().unwrap();
        meta.raw_set(readonly_source(), &held).unwrap();
        read_only.set_metatable(Some(meta)).unwrap();
        assert!(read_only.is_empty(), "to mlua it holds nothing");

        for table in [&held, &read_only] {
            let given = GivenTable::of(table);
            assert_eq!((given.len(), given.is_empty()), (2, false));
            assert_eq!(given.get::<String>("name").unwrap(), "c");
            assert_eq!(given.pairs::<Value, Value>().count(), 3);
            let items: Vec<String> = given.items().collect::<mlua::Result<_>>().unwrap();
            assert_eq!(items, ["a", "b"]);
        }
    }
}
