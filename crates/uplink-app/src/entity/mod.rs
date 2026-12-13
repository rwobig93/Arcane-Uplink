//! Actions on entities (processes, services, files) shared by the pages.

pub mod agent;
pub mod elevated;
pub mod facade;
pub mod flow;
pub mod job;
pub mod local;
pub mod messages;
pub mod plan;
pub mod target;

pub use self::facade::{EntityActions, EntityFacts};
pub use self::flow::{EntityActionFlow, FlowMessage, FlowOutcome};
pub use self::job::{JobEvent, JobFinish, JobHandle};
pub use self::messages::{ActionError, ApprovalOutcome};
pub use self::plan::{ActionPlan, Approval, Route};
pub use self::target::{EntityTarget, EntityVerb, ForceDeleteChoice, JobOptions};
