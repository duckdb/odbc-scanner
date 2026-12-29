use duckdb_neo::{Error, Result, bind_arguments::BindArguments, signature::SignatureBuilder};

use crate::{
    arguments::{named, optional},
    dbms::Dbms,
};

macro_rules! quirks {
    ($($(#[$doc:meta])+ $name:ident: $type:ty = $default:expr,)+) => {
        /// How to work around the peculiarities of a driver. Callers can override each quirk by a named argument.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Quirks {
            $($(#[$doc])+ pub $name: $type,)+
        }

        impl Default for Quirks {
            fn default() -> Self {
                Self { $($name: $default,)+ }
            }
        }

        impl Quirks {
            /// Adds a named parameter for every quirk.
            pub fn add_parameters(signature: SignatureBuilder) -> SignatureBuilder {
                signature$(.param(optional::<$type>(stringify!($name))))+
            }

            fn override_by(&mut self, arguments: &BindArguments<'_>) -> Result<()> {
                $(if let Some(value) = named(arguments, stringify!($name))? {
                    self.$name = value;
                })+
                Ok(())
            }
        }
    };
}

quirks! {
    /// Fetch DECIMAL columns as text.
    decimal_columns_as_chars: bool = false,
    /// Request the precision and scale of DECIMAL columns through the row descriptor.
    decimal_columns_precision_through_ard: bool = false,
    /// Fetch DECIMAL columns as `SQL_ARD_TYPE` instead of `SQL_C_NUMERIC`.
    decimal_columns_as_ard_type: bool = false,
    /// Pass DECIMAL parameters as text.
    decimal_params_as_chars: bool = false,
    /// Pass integer parameters as DECIMAL.
    integral_params_as_decimals: bool = false,
    /// Close the cursor before a statement is executed.
    reset_stmt_before_execute: bool = false,
    /// Pass TIME parameters as `SQL_SS_TIME2`, which keeps their fraction.
    time_params_as_ss_time2: bool = false,
    /// Return timestamp columns as TIMESTAMP_NS.
    timestamp_columns_as_timestamp_ns: bool = false,
    /// Return timestamp columns that the driver calls DATE as DATE.
    timestamp_columns_with_typename_date_as_date: bool = false,
    /// The digits of a second's fraction that timestamp parameters may have.
    timestamp_max_fraction_precision: u8 = 9,
    /// Pass TIMESTAMP parameters as `SQL_SF_TIMESTAMP_NTZ`.
    timestamp_params_as_sf_timestamp_ntz: bool = false,
    /// Accepted for SQL Server, without an effect so far.
    timestamptz_params_as_ss_timestampoffset: bool = false,
    /// Fetch long values again as a whole, for drivers that cannot continue a value.
    var_len_data_single_part: bool = false,
    /// The size from which text and binary parameters are passed as `LONG` types.
    var_len_params_long_threshold_bytes: u32 = 4000,
    /// Fetch into bound columns instead of calling `SQLGetData` for each value.
    enable_columns_binding: bool = false,
}

const MAX_FRACTION_PRECISION: u8 = 9;

impl Quirks {
    /// The quirks of a system, changed by the caller's arguments.
    pub fn resolve(dbms: Dbms, arguments: &BindArguments<'_>) -> Result<Self> {
        let mut quirks = Self::of(dbms);
        quirks.override_by(arguments)?;

        let precision = quirks.timestamp_max_fraction_precision;
        if precision > MAX_FRACTION_PRECISION {
            return Err(Error::invalid_input(format!(
                "Invalid value for user option 'timestamp_max_fraction_precision': {precision}, max value: \
                 {MAX_FRACTION_PRECISION}"
            )));
        }
        Ok(quirks)
    }

    fn of(dbms: Dbms) -> Self {
        let default = Self::default();
        match dbms {
            Dbms::Oracle => Self {
                var_len_params_long_threshold_bytes: 4000,
                decimal_columns_precision_through_ard: true,
                integral_params_as_decimals: true,
                timestamp_columns_with_typename_date_as_date: true,
                enable_columns_binding: true,
                ..default
            },
            Dbms::Mssql => Self {
                var_len_params_long_threshold_bytes: 8000,
                decimal_columns_precision_through_ard: true,
                decimal_columns_as_ard_type: true,
                decimal_params_as_chars: true,
                time_params_as_ss_time2: true,
                timestamp_max_fraction_precision: 7,
                timestamptz_params_as_ss_timestampoffset: true,
                ..default
            },
            Dbms::Db2 => Self {
                decimal_params_as_chars: true,
                decimal_columns_as_chars: true,
                enable_columns_binding: true,
                ..default
            },
            Dbms::MariaDb | Dbms::MySql | Dbms::Firebird | Dbms::Spark => Self {
                decimal_params_as_chars: true,
                decimal_columns_as_chars: true,
                ..default
            },
            // PostgreSQL's NUMERIC goes beyond 38 digits, NaN and infinity included, and its driver cuts such values
            // to fit SQL_NUMERIC_STRUCT.
            Dbms::PostgreSql | Dbms::FlightSql => Self {
                decimal_columns_as_chars: true,
                ..default
            },
            Dbms::Snowflake => Self {
                decimal_columns_precision_through_ard: true,
                decimal_params_as_chars: true,
                timestamp_params_as_sf_timestamp_ntz: true,
                ..default
            },
            Dbms::ClickHouse => Self {
                decimal_params_as_chars: true,
                decimal_columns_as_chars: true,
                reset_stmt_before_execute: true,
                var_len_data_single_part: true,
                ..default
            },
            Dbms::Informix => Self {
                var_len_params_long_threshold_bytes: 65478,
                ..default
            },
            Dbms::Generic => default,
        }
    }
}
