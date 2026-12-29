//! The SQL functions of the extension.

pub mod connect;
pub mod copy;
pub mod list_data_sources;
pub mod list_drivers;
pub mod query;
pub mod session;

use std::sync::{Mutex, PoisonError};

use duckdb_neo::{
    Error, Result,
    data_chunk::VectorCollection,
    enums::{FunctionProperty, FunctionPropertyStability},
    scalar::{ScalarCallbacks, ScalarFunctionBuilder},
    vector::{NativeElement, ReadableNativeElement, Unknown},
};

use crate::arguments::type_id;

/// The category of the functions in `duckdb_functions()`.
const CATEGORY: &str = "odbc";

/// Functions that act on connections run for every call, whatever their arguments are.
fn with_side_effects<T: ScalarCallbacks>(
    builder: ScalarFunctionBuilder<T>,
) -> ScalarFunctionBuilder<T> {
    builder
        .set_property(FunctionProperty::Stability(
            FunctionPropertyStability::Volatile,
        ))
        .set_property(FunctionProperty::HasSpecialNullHandling(true))
}

/// Reads an argument of the first row, or `None` when it is NULL. The functions run once per batch of rows.
fn first_row<T: FirstRow>(arguments: &mut VectorCollection, index: usize) -> Result<Option<T>> {
    let name = T::TYPE_NAME;
    let count = arguments.col_count();
    if index >= count {
        return Err(Error::invalid_input(format!(
            "Cannot extract {name} function argument: column not found, column: {index}, columns count: {count}"
        )));
    }
    if arguments.row_count()? == 0 {
        return Err(Error::invalid_input(format!(
            "Cannot extract {name} function argument: vector contains no rows, column: {index}, columns count: {count}"
        )));
    }

    let mut vector = arguments.get_vector_at_mut::<Unknown>(index)?;
    vector.flatten()?;
    if vector.reader()?.is_null(0)? {
        return Ok(None);
    }
    let id = type_id(vector.logical_type())?;
    if id != T::Element::TYPE_ID {
        return Err(Error::invalid_input(format!(
            "Cannot extract {name} function argument: invalid column type: {}, expected: {}, column: {index}, columns \
             count: {count}",
            id as u32,
            T::Element::TYPE_ID as u32
        )));
    }
    let vector = vector.cast::<T::Element>()?;
    let value = vector.reader()?.get(0)?;
    Ok(value.map(T::from_element))
}

/// A type of arguments that [`first_row`] reads.
trait FirstRow: Sized {
    const TYPE_NAME: &'static str;
    type Element: ReadableNativeElement;

    fn from_element(element: <Self::Element as ReadableNativeElement>::Ref<'_>) -> Self;
}

impl FirstRow for i64 {
    const TYPE_NAME: &'static str = "BIGINT";
    type Element = i64;

    fn from_element(element: &i64) -> Self {
        *element
    }
}

impl FirstRow for String {
    const TYPE_NAME: &'static str = "VARCHAR";
    type Element = String;

    fn from_element(element: &str) -> Self {
        element.to_owned()
    }
}

/// Rows that a table function reads at once when it runs and then returns in chunks.
enum Listing<T> {
    Pending,
    Rows(std::vec::IntoIter<T>),
}

impl<T> Listing<T> {
    fn next_chunk(
        listing: Option<&Mutex<Self>>,
        capacity: usize,
        read: impl FnOnce() -> Result<Vec<T>>,
    ) -> Result<Vec<T>> {
        let mut listing = listing
            .ok_or_else(|| Error::internal("a listing runs without its state"))?
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Self::Pending = *listing {
            *listing = Self::Rows(read()?.into_iter());
        }
        match &mut *listing {
            Self::Pending => Ok(Vec::new()),
            Self::Rows(rows) => Ok(rows.take(capacity).collect()),
        }
    }
}
