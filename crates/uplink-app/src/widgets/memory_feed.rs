//! The memory breakdown for the memory grid widgets. The widget broadcast does not carry it, so
//! it is fetched on demand: one timer and at most one request for all windows, and neither while
//! no memory grid shows.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use iced::{Subscription, Task};
use uplink_host::ipc::HostHandle;

use super::bodies::memory_grid::MemoryReading;
use super::Message;
use crate::features::resources::live::client::ResourcesClient;
use crate::features::resources::memory::client::fetch;

/// Each request lists every process, so not faster than the Memory tab.
const REFRESH: Duration = Duration::from_secs(2);

pub struct MemoryFeed {
    client: ResourcesClient,
    /// Memory grid windows showing.
    shown: usize,
    /// A memory grid window opened since the last [`Self::follow`].
    opened: bool,
    in_flight: bool,
    requests: u64,
}

impl fmt::Debug for MemoryFeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryFeed")
            .field("shown", &self.shown)
            .field("in_flight", &self.in_flight)
            .field("requests", &self.requests)
            .finish_non_exhaustive()
    }
}

impl MemoryFeed {
    pub fn new(host: Arc<HostHandle>) -> Self {
        Self {
            client: ResourcesClient::new(host),
            shown: 0,
            opened: false,
            in_flight: false,
            requests: 0,
        }
    }

    /// Notes a new window, which wants a reading without waiting for the timer.
    pub fn opened(&mut self) {
        self.opened = true;
    }

    /// Takes the number of memory grids showing; reads at once when one appeared.
    pub fn follow(&mut self, shown: usize) -> Task<Message> {
        let appeared = std::mem::take(&mut self.opened) || shown > self.shown;
        self.shown = shown;
        if appeared {
            self.request()
        } else {
            Task::none()
        }
    }

    /// Asks for a reading, unless nothing shows it or a request is already running.
    pub fn request(&mut self) -> Task<Message> {
        if self.shown == 0 || self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        self.requests += 1;
        Task::perform(fetch(self.client.clone()), |result| {
            Message::MemoryLoaded(
                result
                    .map(|loaded| MemoryReading::new(&loaded))
                    .map_err(|failure| failure.message()),
            )
        })
    }

    /// The running request answered.
    pub fn finished(&mut self) {
        self.in_flight = false;
    }

    pub fn polling(&self) -> bool {
        self.shown > 0
    }

    #[cfg(test)]
    pub fn requests(&self) -> u64 {
        self.requests
    }

    pub fn subscription(&self) -> Subscription<Message> {
        if self.polling() {
            iced::time::every(REFRESH).map(|_| Message::MemoryPoll)
        } else {
            Subscription::none()
        }
    }
}
