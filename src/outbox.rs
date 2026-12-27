use std::time::Duration;

use crate::api::AppState;

pub fn spawn(state: AppState, deliver_cable: bool) -> Option<tokio::task::JoinHandle<()>> {
    if !state.store.is_shared() {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut cable_leases = std::collections::HashMap::new();
        let mut sequence = match state.store.outbox_latest_sequence().await {
            Ok(sequence) => sequence,
            Err(error) => {
                tracing::error!("could not initialize outbox dispatcher: {error}");
                0
            }
        };
        loop {
            if state.is_draining() {
                break;
            }
            match state.store.outbox_after(sequence, 500).await {
                Ok(events) if events.is_empty() => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Ok(events) => {
                    for (next, event) in events {
                        if deliver_cable {
                            let resource = format!("outbox:cable:{}", event.room_id);
                            match state
                                .store
                                .acquire_lease(&resource, &state.instance_id, 60)
                                .await
                            {
                                Ok(Some(lease)) => {
                                    cable_leases.insert(resource, lease);
                                    if let Some(cable) = &state.cable {
                                        cable.enqueue(&event);
                                    }
                                }
                                Ok(None) => {
                                    // Another worker owns this room's cable
                                    // lease; drop our stale entry so the map
                                    // does not grow without bound.
                                    cable_leases.remove(&resource);
                                }
                                Err(error) => {
                                    tracing::warn!("could not acquire cable outbox lease: {error}")
                                }
                            }
                        }
                        state.bus.publish(event);
                        sequence = next;
                    }
                    if let Err(error) = state.store.refresh().await {
                        tracing::error!("could not refresh state after outbox delivery: {error}");
                    }
                }
                Err(error) => {
                    tracing::error!("outbox delivery failed: {error}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        for (_, lease) in cable_leases {
            let _ = state.store.release_lease(&lease).await;
        }
    }))
}
