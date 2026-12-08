//! ServerHandle datagram mirror and reflector helpers.

use super::*;

impl ServerHandle {
    pub(super) fn set_datagram_reflector_impl(
        &self,
        rule: Option<crate::datagram_reflector::DatagramReflectorRuleInput>,
    ) -> Result<()> {
        let compiled = match rule {
            None => None,
            Some(input) => match crate::datagram_reflector::compile(&input) {
                Ok(rule) => Some(std::sync::Arc::new(rule)),
                Err(crate::datagram_reflector::RuleError::Shape(message)) => {
                    return Err(napi::Error::new(
                        napi::Status::InvalidArg,
                        format!("TypeError: {message}"),
                    ));
                }
                Err(crate::datagram_reflector::RuleError::Range(message)) => {
                    return Err(napi::Error::new(
                        napi::Status::InvalidArg,
                        format!("RangeError: {message}"),
                    ));
                }
            },
        };
        crate::datagram_reflector::set_rule(self.server_id, compiled);
        Ok(())
    }
}
