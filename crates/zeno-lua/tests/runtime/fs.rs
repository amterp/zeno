use zeno_lua::host::JsonMap;
use zeno_lua::runtime::Ran;
use zeno_lua::testing::Harness;

use crate::bench::plugin;

#[test]
fn fs_uses_the_offline_host_to_read_write_and_stat_binary_files() {
    let source = plugin(
        "subject",
        r#"
zeno.action("files", {title = "Files"}, function()
  local path = "~/scratch/bytes"
  local absent = zeno.fs.stat(path)
  assert(absent.ok and not absent.exists and absent.kind == nil)
  assert(zeno.fs.write(path, "first").reason == "not_found")
  local wrote = zeno.fs.write(path, "\0\255", {create_parents = true})
  assert(wrote.ok and wrote.bytes == 2)
  assert(zeno.fs.write(path, "data", {append = true}).ok)
  local stats = zeno.fs.stat("scratch/bytes")
  assert(stats.exists and stats.kind == "file" and stats.size_bytes == 6)
  assert(type(stats.modified_at_ms) == "number")
  assert(zeno.fs.read(path, {max_bytes = 5}).reason == "too_large")
  local read = zeno.fs.read(path)
  assert(read.ok and read.bytes == 6 and read.content == "\0\255data")
  assert(not pcall(zeno.fs.stat, "file\0here"))
  return "checked"
end)
"#,
    );
    let mut harness = Harness::new(&source).unwrap();
    let Ran::Done(result) = harness.run_action("files", JsonMap::new(), None, None).unwrap() else {
        panic!("filesystem calls should finish in the handler");
    };
    assert_eq!((result.exit, result.stdout.as_str()), (0, "checked"), "{result:?}");
}
