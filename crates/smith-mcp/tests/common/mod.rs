use std::path::Path;
use std::sync::Arc;

use smith_tools::Workspace;

pub fn workspace(dir: &Path) -> Arc<Workspace> {
    let policy = smith_policy::Policy::new(&smith_config::Config::default(), None).expect("policy");
    Arc::new(Workspace::open(dir, policy.paths().clone()).expect("workspace"))
}
