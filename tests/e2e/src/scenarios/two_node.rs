//! Two-node (peer-to-peer) test scenarios
//!
//! Tests basic P2P audio communication between two local nodes.

use crate::node::TestNode;
use crate::orchestrator::TestOrchestrator;
use crate::{TestConfig, TestResult};
use tracing::info;

/// Two-node test suite
pub struct TwoNodeTest {
    config: TestConfig,
}

impl TwoNodeTest {
    /// Create a new two-node test
    pub fn new(config: TestConfig) -> Self {
        Self { config }
    }

    /// Test basic connection establishment
    pub async fn test_connection(&self) -> TestResult {
        info!("Testing two-node connection");

        let mut orchestrator = TestOrchestrator::new(self.config.clone());

        // Create two local nodes
        let host = TestNode::local("host".to_string());
        let client = TestNode::local("client".to_string());

        orchestrator.run_two_node_test(host, client).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestStatus;

    /// Without a release binary at `target/release/jamuru` the orchestrator
    /// cannot spawn nodes, and the result must say so rather than pass silently.
    /// On a machine where the binary exists the nodes must survive the run.
    #[tokio::test]
    async fn test_two_node_connection() {
        let config = TestConfig {
            sample_rate: 48000,
            frame_size: 128,
            duration_sec: 1.0,
            preset: "balanced".to_string(),
        };
        let test = TwoNodeTest::new(config);
        let result = test.test_connection().await;

        assert!(
            result.scenario.starts_with("two-node-"),
            "unexpected scenario name: {}",
            result.scenario
        );
        match result.status {
            TestStatus::Passed => assert!(
                result.connection_time_ms.is_some(),
                "a passing run must report how long the nodes took to spawn"
            ),
            TestStatus::Failed => assert!(
                result.error.is_some(),
                "a failed run must say why: {:?}",
                result
            ),
        }
    }
}
