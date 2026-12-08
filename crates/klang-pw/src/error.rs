//! Error types for `klang-pw`.

use thiserror::Error;

use crate::model::{LinkId, NodeId, PortId};

/// Result alias for PipeWire backend operations.
pub type Result<T> = std::result::Result<T, PwError>;

/// Errors returned by [`crate::PipeWireBackend`] implementations.
#[derive(Debug, Error)]
pub enum PwError {
    /// Referenced PipeWire node does not exist.
    #[error("unknown pipewire node {0}")]
    UnknownNode(NodeId),

    /// Referenced PipeWire port does not exist.
    #[error("unknown pipewire port {0}")]
    UnknownPort(PortId),

    /// Referenced PipeWire link does not exist.
    #[error("unknown pipewire link {0}")]
    UnknownLink(LinkId),

    /// A Klang virtual node with the same `node.name` already exists.
    #[error("virtual node {0:?} already exists")]
    DuplicateVirtualNode(String),

    /// Attempted to destroy a node that is not owned by `klangd`.
    #[error("node {0} is not managed by klangd")]
    NotKlangManaged(NodeId),

    /// No compatible output -> input audio port pairs exist between the two nodes.
    #[error("no compatible audio ports between node {output} and node {input}")]
    IncompatiblePorts {
        /// Source node ID.
        output: NodeId,
        /// Destination node ID.
        input: NodeId,
    },

    /// Invalid virtual node specification or parameter value.
    #[error("invalid pipewire specification: {0}")]
    InvalidSpec(String),

    /// Live PipeWire daemon connection or protocol failure.
    #[error("pipewire backend error: {0}")]
    Backend(String),
}
