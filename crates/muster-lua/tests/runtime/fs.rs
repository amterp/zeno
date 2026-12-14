use muster_lua::host::JsonMap;
use muster_lua::runtime::Ran;
use muster_lua::testing::Harness;

use crate::bench::plugin;

#[test]
fn fs_uses_the_offline_host_to_read_write_and_stat_binary_files() {
    let source = plugin(
        "subject",
        r#"
muster.action("files", {title = "Files"}, function()
  local path = "~/scratch/bytes"
  local absent = muster.fs.stat(path)
  assert(absent.ok and not absent.exists and absent.kind == nil)
  assert(muster.fs.write(path, "first").reason == "not_found")
  local wrote = muster.fs.write(path, "\0\255", {create_parents = true})
  assert(wrote.ok and wrote.bytes == 2)
  assert(muster.fs.write(path, "data", {append = true}).ok)
  local stats = muster.fs.stat("scratch/bytes")
  assert(stats.exists and stats.kind == "file" and stats.size_bytes == 6)
  assert(type(stats.modified_at_ms) == "number")
  assert(muster.fs.read(path, {max_bytes = 5}).reason == "too_large")
  local read = muster.fs.read(path)
  assert(read.ok and read.bytes == 6 and read.content == "\0\255data")
  assert(not pcall(muster.fs.stat, "file\0here"))
  return "checked"
end)
"#,
    );
    let mut harness = Harness::new(&source).unwrap();
    let Ran::Done(result) = harness.run_action("files", JsonMap::new(), None).unwrap() else {
        panic!("filesystem calls should finish in the handler");
    };
    assert_eq!((result.exit, result.stdout.as_str()), (0, "checked"), "{result:?}");
}
