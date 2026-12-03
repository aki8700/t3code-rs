use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};
use uuid::Uuid;

macro_rules! define_uuid_id {
    ($name:ident) => {
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            pub const fn from_uuid(id: Uuid) -> Self {
                Self(id)
            }

            pub const fn nil() -> Self {
                Self(Uuid::nil())
            }

            pub const fn as_uuid(&self) -> &Uuid {
                &self.0
            }

            pub const fn into_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::from_str(s).map(Self)
            }
        }

        impl From<Uuid> for $name {
            fn from(id: Uuid) -> Self {
                Self(id)
            }
        }

        impl From<$name> for Uuid {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl AsRef<Uuid> for $name {
            fn as_ref(&self) -> &Uuid {
                &self.0
            }
        }

        impl PartialEq<Uuid> for $name {
            fn eq(&self, other: &Uuid) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<$name> for Uuid {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }
    };
}

define_uuid_id!(ProjectId);
define_uuid_id!(ThreadId);
define_uuid_id!(RunId);
define_uuid_id!(TurnItemId);
define_uuid_id!(AttachmentId);
define_uuid_id!(BoardId);
define_uuid_id!(PendingRequestId);

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Serialize, de::DeserializeOwned};

    fn assert_transparent_roundtrip<T>(id: T, raw: Uuid)
    where
        T: Copy
            + Eq
            + fmt::Debug
            + fmt::Display
            + FromStr<Err = uuid::Error>
            + Serialize
            + DeserializeOwned,
        T: Into<Uuid> + From<Uuid> + AsRef<Uuid> + PartialEq<Uuid>,
    {
        let json = serde_json::to_string(&id).unwrap();
        let raw_json = serde_json::to_string(&raw).unwrap();
        assert_eq!(json, raw_json);
        let parsed: T = serde_json::from_str(&raw_json).unwrap();
        assert_eq!(parsed, id);
        assert_eq!(parsed, raw);
        assert_eq!(parsed.to_string(), raw.to_string());
        assert_eq!(T::from_str(&raw.to_string()).unwrap(), id);
        assert_eq!(parsed.as_ref(), &raw);
        let back: Uuid = parsed.into();
        assert_eq!(back, raw);
    }

    #[test]
    fn newtype_ids_preserve_transparent_uuid_wire_format() {
        let u = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        assert_transparent_roundtrip(ProjectId::from_uuid(u), u);
        assert_transparent_roundtrip(ThreadId::from_uuid(u), u);
        assert_transparent_roundtrip(RunId::from_uuid(u), u);
        assert_transparent_roundtrip(TurnItemId::from_uuid(u), u);
        assert_transparent_roundtrip(AttachmentId::from_uuid(u), u);
        assert_transparent_roundtrip(BoardId::from_uuid(u), u);
        assert_transparent_roundtrip(PendingRequestId::from_uuid(u), u);
    }
}
