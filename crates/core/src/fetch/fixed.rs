use duckdb_neo::{
    Result,
    vector::{Unknown, Vector, WritableNativeElement},
};
use odbc_defs::*;

use super::{ColumnFetcher, Place, Source};
use crate::odbc::{ColumnBinding, FetchTarget};

/// Fetches values that have a C type of fixed size.
pub struct FixedFetcher<C, T> {
    place: Place,
    c_type: SQLSMALLINT,
    bound_c_type: SQLSMALLINT,
    /// The type that errors name.
    reported_c_type: SQLSMALLINT,
    convert: fn(C) -> T,
    bound: Box<Bound<C>>,
    rows: Vec<Option<T>>,
}

/// Where the driver puts the value of the current row when the column is bound.
#[derive(Default)]
pub struct Bound<C> {
    value: C,
    indicator: SQLLEN,
}

impl<C: FetchTarget> Bound<C> {
    /// Clears the value and returns where it is. The box must stay alive while the column is bound.
    pub fn binding(self: &mut Box<Self>, c_type: SQLSMALLINT) -> ColumnBinding {
        **self = Self::default();
        let bound = &raw mut **self;
        // SAFETY: `bound` points to a live allocation, only the addresses of its fields are taken.
        let (value, indicator) = unsafe { (&raw mut (*bound).value, &raw mut (*bound).indicator) };
        ColumnBinding {
            c_type,
            value: value.cast(),
            length: size_of::<C>(),
            indicator,
        }
    }

    /// The value of the current row, `None` for NULL.
    pub fn read(&self) -> Option<C> {
        // SAFETY: the reference is valid. The driver writes through its own pointer, but only during SQLFetch.
        let Self { value, indicator } = unsafe { (&raw const *self).read_volatile() };
        (indicator != SQL_NULL_DATA).then_some(value)
    }
}

impl<C: FetchTarget, T> FixedFetcher<C, T> {
    /// `C` must be the C type of `c_type`.
    pub fn new(place: Place, c_type: SQLSMALLINT, convert: fn(C) -> T) -> Self {
        Self {
            place,
            c_type,
            bound_c_type: c_type,
            reported_c_type: c_type,
            convert,
            bound: Box::default(),
            rows: Vec::new(),
        }
    }

    pub fn bound_as(mut self, c_type: SQLSMALLINT) -> Self {
        self.bound_c_type = c_type;
        self
    }

    pub fn reported_as(mut self, c_type: SQLSMALLINT) -> Self {
        self.reported_c_type = c_type;
        self
    }

    fn read(&self, source: Source<'_>) -> Result<Option<C>> {
        if source.quirks.enable_columns_binding {
            return Ok(self.bound.read());
        }

        let mut value = [C::default()];
        let Place { index, odbc_type } = &self.place;
        // SAFETY: the fetcher was made for a C type that is stored in a `C`.
        let part = unsafe { source.statement.data(*index, self.c_type, &mut value) }.map_err(|ret| {
            let what = if self.c_type == SQL_C_GUID {
                format!(
                    "'SQLGetData' for UUID failed, column index: {index}, query: '{}'",
                    source.query
                )
            } else {
                format!(
                    "'SQLGetData' failed, C type: {}, column index: {index}, column type: {odbc_type},  query: '{}'",
                    self.reported_c_type, source.query
                )
            };
            source.statement.error(what, ret)
        })?;
        Ok((part.length != SQL_NULL_DATA).then_some(value[0]))
    }
}

impl<C, T> ColumnFetcher for FixedFetcher<C, T>
where
    C: FetchTarget,
    T: WritableNativeElement<Write = T> + Send,
{
    unsafe fn bind(&mut self, source: Source<'_>) -> Result<()> {
        if !source.quirks.enable_columns_binding {
            return Ok(());
        }
        let binding = self.bound.binding(self.bound_c_type);
        let Place { index, odbc_type } = &self.place;
        // SAFETY: the box keeps the value and the indicator in place for as long as the caller keeps the fetcher.
        unsafe { source.statement.bind_column(*index, binding) }.map_err(|ret| {
            let what = format!(
                "'SQLBindCol' failed, C type: {}, column index: {index}, column type: {odbc_type},  query: '{}'",
                if self.reported_c_type == self.c_type {
                    self.bound_c_type
                } else {
                    self.reported_c_type
                },
                source.query
            );
            source.statement.error(what, ret)
        })
    }

    fn reset(&mut self) {
        self.rows.clear();
    }

    fn fetch(&mut self, source: Source<'_>) -> Result<()> {
        let value = self.read(source)?;
        self.rows.push(value.map(self.convert));
        Ok(())
    }

    fn write(&mut self, vector: Vector<'_, Unknown>) -> Result<()> {
        let mut vector = vector.cast::<T>()?;
        vector.set_size(self.rows.len())?;
        let mut writer = vector.writer()?;
        for (row, value) in self.rows.drain(..).enumerate() {
            writer.set_option(row, value.as_ref())?;
        }
        Ok(())
    }
}
