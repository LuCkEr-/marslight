//! Asks a server on the Internet whether the ports of a stream are open.

use std::ffi::CString;

use super::CoreLease;
use crate::ffi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectivityTestResult {
    Passed,
    Failed { port_flags: u32 },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConnectivityTestError {
    #[error("connectivity test server contains an embedded NUL byte")]
    EmbeddedNul,
    #[error("connectivity test reference port must be non-zero")]
    InvalidReferencePort,
    #[error("connectivity test must include at least one port flag")]
    EmptyPortFlags,
    #[error("connectivity test contains unsupported port flags 0x{unsupported:08x}")]
    InvalidPortFlags { unsupported: u32 },
    #[error("connectivity test could not complete")]
    Inconclusive,
    #[error("native streaming core is busy")]
    CoreBusy,
}

/// Tests the client-side GameStream ports through the vendored common-c
/// connectivity probe. The probe requires an Internet-reachable loopback
/// server. It takes an idle core until the probe has completed.
pub fn test_client_connectivity(
    test_server: &str,
    reference_port: u16,
    test_port_flags: u32,
) -> Result<ConnectivityTestResult, ConnectivityTestError> {
    let server = CString::new(test_server).map_err(|_| ConnectivityTestError::EmbeddedNul)?;
    validate_connectivity_parameters(reference_port, test_port_flags)?;
    let core = CoreLease::acquire().ok_or(ConnectivityTestError::CoreBusy)?;
    // SAFETY: the C string outlives this synchronous call.
    let result = unsafe {
        (core.api().LiTestClientConnectivity)(server.as_ptr(), reference_port, test_port_flags)
    };
    connectivity_result_from_raw(result)
}

fn validate_connectivity_parameters(
    reference_port: u16,
    test_port_flags: u32,
) -> Result<(), ConnectivityTestError> {
    if reference_port == 0 {
        return Err(ConnectivityTestError::InvalidReferencePort);
    }
    if test_port_flags == 0 {
        return Err(ConnectivityTestError::EmptyPortFlags);
    }
    let unsupported = if test_port_flags == ffi::ML_PORT_FLAG_ALL {
        0
    } else {
        test_port_flags & !ffi::ML_PORT_FLAG_VALID_MASK
    };
    if unsupported != 0 {
        return Err(ConnectivityTestError::InvalidPortFlags { unsupported });
    }
    Ok(())
}

fn connectivity_result_from_raw(
    result: u32,
) -> Result<ConnectivityTestResult, ConnectivityTestError> {
    if result == ffi::ML_TEST_RESULT_INCONCLUSIVE {
        Err(ConnectivityTestError::Inconclusive)
    } else if result == 0 {
        Ok(ConnectivityTestResult::Passed)
    } else {
        Ok(ConnectivityTestResult::Failed { port_flags: result })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_connectivity_probe_arguments() {
        assert_eq!(
            validate_connectivity_parameters(0, ffi::ML_PORT_FLAG_ALL),
            Err(ConnectivityTestError::InvalidReferencePort)
        );
        assert_eq!(
            validate_connectivity_parameters(443, 0),
            Err(ConnectivityTestError::EmptyPortFlags)
        );
        assert_eq!(
            validate_connectivity_parameters(443, 0x8000),
            Err(ConnectivityTestError::InvalidPortFlags {
                unsupported: 0x8000
            })
        );
        assert!(validate_connectivity_parameters(443, ffi::ML_PORT_FLAG_ALL).is_ok());
    }

    #[test]
    fn maps_connectivity_probe_results() {
        assert_eq!(
            connectivity_result_from_raw(0),
            Ok(ConnectivityTestResult::Passed)
        );
        assert_eq!(
            connectivity_result_from_raw(ffi::ML_PORT_FLAG_UDP_47998),
            Ok(ConnectivityTestResult::Failed {
                port_flags: ffi::ML_PORT_FLAG_UDP_47998
            })
        );
        assert_eq!(
            connectivity_result_from_raw(ffi::ML_TEST_RESULT_INCONCLUSIVE),
            Err(ConnectivityTestError::Inconclusive)
        );
    }
}
