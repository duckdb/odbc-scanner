//! Conversions between DuckDB's UUID and ODBC's GUID, whose first fields are numbers in native byte order.

use duckdb_neo::types::UuidValueRaw;
use odbc_defs::SQLGUID;

pub trait ToUuid {
    fn to_uuid(self) -> UuidValueRaw;
}

impl ToUuid for SQLGUID {
    fn to_uuid(self) -> UuidValueRaw {
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(&self.Data1.to_be_bytes());
        bytes[4..6].copy_from_slice(&self.Data2.to_be_bytes());
        bytes[6..8].copy_from_slice(&self.Data3.to_be_bytes());
        bytes[8..].copy_from_slice(&self.Data4);
        UuidValueRaw::from_bytes(bytes)
    }
}

pub trait ToGuid {
    fn to_guid(self) -> SQLGUID;
}

impl ToGuid for UuidValueRaw {
    fn to_guid(self) -> SQLGUID {
        let bytes = self.to_bytes();
        let (fields, rest) = bytes.split_at(8);
        SQLGUID {
            Data1: u32::from_be_bytes([fields[0], fields[1], fields[2], fields[3]]),
            Data2: u16::from_be_bytes([fields[4], fields[5]]),
            Data3: u16::from_be_bytes([fields[6], fields[7]]),
            Data4: std::array::from_fn(|index| rest[index]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guids_keep_their_canonical_order() {
        let guid = SQLGUID {
            Data1: 0x0011_2233,
            Data2: 0x4455,
            Data3: 0x6677,
            Data4: [0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff],
        };
        let expected = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff_u128;
        assert_eq!(guid.to_uuid().to_bytes(), expected.to_be_bytes());
        assert_eq!(guid.to_uuid().to_guid(), guid);
    }
}
