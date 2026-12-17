use msi_contracts::{BackendKind, ContractError, SensorBackend, SensorSample};

#[derive(Debug, Default)]
pub struct StubSensorBackend;

impl SensorBackend for StubSensorBackend {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::Mock
    }

    fn read_sensors(&mut self) -> Result<SensorSample, ContractError> {
        Ok(SensorSample::default())
    }
}
