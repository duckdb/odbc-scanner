/// A database system whose driver or SQL dialect needs special care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dbms {
    Oracle,
    Mssql,
    Db2,
    MariaDb,
    MySql,
    PostgreSql,
    Firebird,
    Snowflake,
    Spark,
    ClickHouse,
    FlightSql,
    Informix,
    Generic,
}

impl Dbms {
    /// Recognizes a system by what its driver reports for `SQL_DBMS_NAME` and `SQL_DRIVER_NAME`.
    pub fn from_names(dbms_name: &str, driver_name: &str) -> Self {
        match dbms_name {
            "Oracle" => Self::Oracle,
            "Microsoft SQL Server" => Self::Mssql,
            name if name.starts_with("DB2") => Self::Db2,
            "MariaDB" => Self::MariaDb,
            "MySQL" => Self::MySql,
            "PostgreSQL" => Self::PostgreSql,
            "Firebird" => Self::Firebird,
            "Snowflake" => Self::Snowflake,
            "Spark SQL" => Self::Spark,
            "ClickHouse" => Self::ClickHouse,
            // Reports the name of the server behind it.
            _ if driver_name == "Arrow Flight ODBC Driver" => Self::FlightSql,
            "Informix" => Self::Informix,
            _ => Self::Generic,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_systems_by_name() {
        let cases = [
            ("Oracle", "", Dbms::Oracle),
            ("DB2/LINUXX8664", "", Dbms::Db2),
            ("Spark SQL", "", Dbms::Spark),
            ("Dremio", "Arrow Flight ODBC Driver", Dbms::FlightSql),
            ("PostgreSQL", "Arrow Flight ODBC Driver", Dbms::PostgreSql),
            ("oracle", "", Dbms::Generic),
            ("DuckDB", "libduckdb_odbc.so", Dbms::Generic),
        ];
        for (dbms, driver, expected) in cases {
            assert_eq!(
                Dbms::from_names(dbms, driver),
                expected,
                "{dbms} / {driver}"
            );
        }
    }
}
