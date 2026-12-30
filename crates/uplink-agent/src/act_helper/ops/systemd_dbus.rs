//! [`SystemdApi`] over the system bus. The helper runs as root, which
//! systemd authorises without polkit.

use std::collections::HashMap;
use std::future::poll_fn;
use std::num::NonZeroUsize;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::OnceCell;
use uplink_proto::actions::ServiceVerb;
use zbus::export::futures_core::Stream;
use zbus::{DBusError, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant};

use super::units::{SystemdApi, SystemdError, UnitInfo};

const BUS_NAME: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Signals queued while a job runs; `JobRemoved` of other jobs included.
const SIGNAL_QUEUE: NonZeroUsize = match NonZeroUsize::new(256) {
    Some(size) => size,
    None => panic!("the signal queue size is non-zero"),
};

fn bus_error(err: zbus::Error) -> SystemdError {
    match err {
        zbus::Error::MethodError(name, message, _) => SystemdError::Method {
            name: name.to_string(),
            message: message.unwrap_or_default(),
        },
        // zbus reports the standard D-Bus errors, such as a refusal, apart.
        zbus::Error::FDO(standard) => SystemdError::Method {
            name: standard.name().to_string(),
            message: standard.description().unwrap_or_default().to_owned(),
        },
        other => SystemdError::Bus(other.to_string()),
    }
}

#[derive(Default)]
pub struct ZbusSystemd {
    connection: OnceCell<zbus::Connection>,
}

impl ZbusSystemd {
    async fn connection(&self) -> Result<&zbus::Connection, SystemdError> {
        self.connection
            .get_or_try_init(zbus::Connection::system)
            .await
            .map_err(|err| SystemdError::Bus(format!("system bus unavailable: {err}")))
    }

    async fn properties(
        &self,
        path: &str,
        interface: &str,
    ) -> Result<HashMap<String, OwnedVariant>, SystemdError> {
        self.connection()
            .await?
            .call_method(
                Some(BUS_NAME),
                path,
                Some(PROPERTIES),
                "GetAll",
                &(interface,),
            )
            .await
            .and_then(|reply| reply.body().deserialize())
            .map_err(bus_error)
    }
}

fn text(properties: &HashMap<String, OwnedVariant>, key: &str) -> Option<String> {
    properties
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| String::try_from(value).ok())
}

fn names(properties: &HashMap<String, OwnedVariant>, key: &str) -> Vec<String> {
    properties
        .get(key)
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| Vec::<String>::try_from(value).ok())
        .unwrap_or_default()
}

#[async_trait]
impl SystemdApi for ZbusSystemd {
    async fn load_unit(&self, name: &str) -> Result<UnitInfo, SystemdError> {
        let path: OwnedObjectPath = self
            .connection()
            .await?
            .call_method(
                Some(BUS_NAME),
                MANAGER_PATH,
                Some(MANAGER),
                "LoadUnit",
                &(name,),
            )
            .await
            .and_then(|reply| reply.body().deserialize())
            .map_err(bus_error)?;
        let unit = self.properties(path.as_str(), UNIT).await?;
        let id = text(&unit, "Id").unwrap_or_else(|| name.to_string());
        let result = if id.ends_with(".service") {
            self.properties(path.as_str(), SERVICE)
                .await
                .ok()
                .and_then(|service| text(&service, "Result"))
        } else {
            None
        };
        Ok(UnitInfo {
            description: text(&unit, "Description"),
            load_state: text(&unit, "LoadState").unwrap_or_default(),
            active_state: text(&unit, "ActiveState").unwrap_or_default(),
            required_by: names(&unit, "RequiredBy"),
            bound_by: names(&unit, "BoundBy"),
            result,
            id,
        })
    }

    async fn run_job(
        &self,
        verb: ServiceVerb,
        unit: &str,
        timeout: Duration,
    ) -> Result<String, SystemdError> {
        let connection = self.connection().await?;
        // systemd only emits JobRemoved to subscribed clients, and the match
        // must exist before the call so a quick job's signal is not missed.
        connection
            .call_method(
                Some(BUS_NAME),
                MANAGER_PATH,
                Some(MANAGER),
                "Subscribe",
                &(),
            )
            .await
            .map_err(bus_error)?;
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(BUS_NAME)
            .path(MANAGER_PATH)
            .interface(MANAGER)
            .member("JobRemoved")
            .build()
            .map_err(bus_error)?;
        let stream = MessageStream::for_match_rule(rule, connection, Some(SIGNAL_QUEUE))
            .await
            .map_err(bus_error)?;
        let method = match verb {
            ServiceVerb::Stop => "StopUnit",
            ServiceVerb::Start => "StartUnit",
            ServiceVerb::Restart => "RestartUnit",
        };
        let job: OwnedObjectPath = connection
            .call_method(
                Some(BUS_NAME),
                MANAGER_PATH,
                Some(MANAGER),
                method,
                &(unit, "replace"),
            )
            .await
            .and_then(|reply| reply.body().deserialize())
            .map_err(bus_error)?;

        let mut stream = std::pin::pin!(stream);
        let wait = async {
            loop {
                let Some(message) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await else {
                    return Err(SystemdError::Bus("the signal stream ended".into()));
                };
                let message = message.map_err(bus_error)?;
                let Ok((_, path, _, result)) = message
                    .body()
                    .deserialize::<(u32, OwnedObjectPath, String, String)>()
                else {
                    continue;
                };
                if path == job {
                    return Ok(result);
                }
            }
        };
        tokio::time::timeout(timeout, wait)
            .await
            .map_err(|_| SystemdError::Timeout)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_standard_refusal_from_systemd_keeps_its_name_and_text() {
        let refusal = zbus::fdo::Error::AccessDenied("Permission denied".into());
        let SystemdError::Method { name, message } = bus_error(refusal.into()) else {
            panic!("the refusal lost its name");
        };
        assert_eq!(name, "org.freedesktop.DBus.Error.AccessDenied");
        assert_eq!(message, "Permission denied");
    }
}
