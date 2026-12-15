//! Parameter binding for generated SQL.

use bytes::BytesMut;
use tokio_postgres::types::{IsNull, Type, to_sql_checked};

/// A bound value. Integers bind to any integer column type, text to text-like types.
/// `Null` binds SQL NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    Int(i64),
    Text(String),
    Null,
}

impl tokio_postgres::types::ToSql for Param {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        match self {
            Param::Int(v) if *ty == Type::INT2 => i16::try_from(*v)?.to_sql(ty, out),
            Param::Int(v) if *ty == Type::INT4 => i32::try_from(*v)?.to_sql(ty, out),
            Param::Int(v) if *ty == Type::INT8 => v.to_sql(ty, out),
            Param::Text(s)
                if matches!(*ty, Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME) =>
            {
                s.as_str().to_sql(ty, out)
            }
            Param::Null => Ok(IsNull::Yes),
            _ => Err(format!("cannot bind {self:?} to a {ty} parameter").into()),
        }
    }

    fn accepts(ty: &Type) -> bool {
        matches!(
            *ty,
            Type::INT2
                | Type::INT4
                | Type::INT8
                | Type::TEXT
                | Type::VARCHAR
                | Type::BPCHAR
                | Type::NAME
        )
    }

    to_sql_checked!();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_postgres::types::ToSql;

    #[test]
    fn integers_bind_to_every_integer_width() {
        let mut out = BytesMut::new();
        assert!(Param::Int(7).to_sql(&Type::INT4, &mut out).is_ok());
        assert!(Param::Int(7).to_sql(&Type::INT2, &mut out).is_ok());
        assert!(Param::Int(7).to_sql(&Type::INT8, &mut out).is_ok());
    }

    #[test]
    fn out_of_range_and_mismatched_types_are_rejected() {
        let mut out = BytesMut::new();
        assert!(Param::Int(i64::MAX).to_sql(&Type::INT2, &mut out).is_err());
        assert!(
            Param::Text("x".into())
                .to_sql(&Type::INT4, &mut out)
                .is_err()
        );
        assert!(!Param::accepts(&Type::BOOL));
    }
}
