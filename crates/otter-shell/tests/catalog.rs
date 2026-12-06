//! `otter-shell`'s shard descriptions, object types and catalog entries:
//! available without starting the Tokio runtime or any child process. Also
//! run with the `docs` and `pty` features off.

use otter_core::Catalog;
#[cfg(not(feature = "docs"))]
use otter_core::describe::Params;
use otter_io::runtime::runtime_started;

#[test]
fn every_shard_is_described_and_joins_the_core_catalog() {
  let catalog = Catalog::new(&[otter_core::shards::CATALOG, otter_shell::CATALOG])
    .unwrap()
    .with_objects(&[otter_shell::OBJECTS])
    .unwrap();
  let index = catalog.index_json();

  // `CATALOG` must match the sum of the sub-catalogs without drift.
  #[cfg_attr(not(feature = "pty"), allow(unused_mut))]
  let mut expected: Vec<&str> = otter_shell::PROCESS_CATALOG
    .iter()
    .map(|t| t.desc.name)
    .collect();
  #[cfg(feature = "pty")]
  expected.extend(otter_shell::SHELL_CATALOG.iter().map(|t| t.desc.name));
  let actual: Vec<&str> = otter_shell::CATALOG.iter().map(|t| t.desc.name).collect();
  assert_eq!(actual, expected);

  for ty in otter_shell::CATALOG {
    let name = ty.desc.name;
    assert!(index.contains(&format!("\"name\":\"{name}\"")), "{name}");
    let json = catalog.describe_json(name).unwrap();
    assert!(json.contains("\"targets\":\"native-only\""), "{json}");
    assert!(json.contains("\"io\":true"), "{json}");
    assert!(ty.desc.is_documented(), "{name} should declare its params");
    #[cfg(feature = "docs")]
    assert!(
      !ty.desc.summary.is_empty(),
      "{name} should have summary prose"
    );
    #[cfg(not(feature = "docs"))]
    {
      assert!(
        ty.desc.summary.is_empty() && ty.desc.help.is_empty(),
        "{name} must drop prose when docs feature is off"
      );
      if let Params::Declared(params) = ty.desc.params {
        for p in params {
          assert!(
            p.help.is_empty(),
            "{name}.{} must drop param help when docs feature is off",
            p.name
          );
        }
      }
    }
  }

  let run = catalog.describe_json("Process.Run").unwrap();
  assert!(run.contains("\"name\":\"executable\",\"index\":0"), "{run}");
  assert!(run.contains("\"output\":{\"kind\":\"dynamic\""), "{run}");

  let shell = catalog.describe_json("Process.Shell").unwrap();
  assert!(
    shell.contains("\"name\":\"command\",\"index\":0"),
    "{shell}"
  );

  #[cfg(feature = "pty")]
  {
    assert_eq!(otter_shell::OBJECTS.len(), 1);
    assert!(catalog.object_type("Shell.Session").is_some());
    let open = catalog.describe_json("Shell.Open").unwrap();
    assert!(open.contains("Shell.Session"), "{open}");
    let exec = catalog.describe_json("Shell.Exec").unwrap();
    assert!(exec.contains("\"name\":\"session\",\"index\":0"), "{exec}");
    assert!(exec.contains("Shell.Session"), "{exec}");
  }

  #[cfg(not(feature = "pty"))]
  {
    assert!(otter_shell::OBJECTS.is_empty());
    assert!(catalog.object_type("Shell.Session").is_none());
    for ty in otter_shell::CATALOG {
      assert!(
        !ty.desc.name.starts_with("Shell."),
        "pty-off catalog must exclude {}",
        ty.desc.name
      );
    }
  }

  assert!(
    !runtime_started(),
    "describing otter-shell shards must not start the Tokio runtime"
  );
}
