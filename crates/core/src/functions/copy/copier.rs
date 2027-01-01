//! Moving the rows of the source into the table, chunk by chunk.

use std::time::Instant;

use duckdb_neo::{
    Result,
    data_chunk::DataChunk,
    vector::{Unknown, Vector, WritableNativeElement},
};
use odbc_defs::*;

use super::{
    BoundCopy,
    options::CopyOptions,
    source::{SourceColumn, SourceReader},
    sql::{create_table_statement, insert_statement},
    transaction::CopyTransaction,
};
use crate::{
    connection::{Connection, ConnectionStatement, Lease},
    odbc::Statement,
    param::{ParamSet, column_params, expected_types},
    quirks::Quirks,
};

/// What a call of the function reports.
pub struct Progress {
    pub completed: bool,
    rows: u64,
    elapsed_seconds: f64,
    rows_per_second: f64,
    create_table: Option<String>,
}

impl Progress {
    /// Writes the only row of a chunk.
    pub fn write(&self, output: &mut DataChunk<'_>) -> Result<()> {
        fn write_value<T: WritableNativeElement>(vector: Vector<'_, Unknown>, value: Option<&T::Write>) -> Result<()> {
            let mut vector = vector.cast::<T>()?;
            vector.set_size(1)?;
            vector.writer()?.set_option(0, value)
        }

        let [completed, rows, elapsed_seconds, rows_per_second, create_table] =
            output.get_vector_array_mut([0, 1, 2, 3, 4])?;
        write_value::<bool>(completed, Some(&self.completed))?;
        write_value::<u64>(rows, Some(&self.rows))?;
        write_value::<f32>(elapsed_seconds, Some(&(self.elapsed_seconds as f32)))?;
        write_value::<f32>(rows_per_second, Some(&(self.rows_per_second as f32)))?;
        write_value::<String>(create_table, self.create_table.as_deref())
    }
}

/// The state of a running copy.
pub struct Copier {
    insert: Insert,
    /// The parameters of a statement that inserts as many rows as the prepared one.
    batch: ParamSet,
    /// The parameters of a statement that inserts one row at a time.
    single: ParamSet,
    source: SourceReader,
    create_table: Option<String>,
    transaction: CopyTransaction,
    started: Instant,
    inserted: u64,
    inserted_in_transaction: u64,
}

impl Copier {
    /// Opens the source, creates the table and prepares the first statement.
    pub fn start(lease: &Lease, bound: &BoundCopy, transaction: CopyTransaction) -> Result<Self> {
        let options = &bound.options;
        let source = SourceReader::open(&options.source)?;
        let statement = lease.statement()?;

        let create_table = if options.create_table {
            let query = create_table(&statement, options, source.columns())?;
            if options.commit_after_create_table {
                transaction.commit_part(lease.connection())?;
            }
            Some(query)
        } else {
            None
        };

        let mut copier = Self {
            insert: Insert::new(statement),
            batch: ParamSet::default(),
            single: ParamSet::default(),
            source,
            create_table,
            transaction,
            started: Instant::now(),
            inserted: 0,
            inserted_in_transaction: 0,
        };
        copier.prepare(bound, options.batch_rows(copier.source.chunk_rows()))?;
        copier.insert.describe_parameters()?;
        copier.single.resize(copier.source.columns().len());
        copier.started = Instant::now();
        Ok(copier)
    }

    pub fn transaction(&self) -> CopyTransaction {
        self.transaction
    }

    fn prepare(&mut self, bound: &BoundCopy, rows: usize) -> Result<()> {
        let query = insert_statement(&bound.options, self.source.columns(), rows)?;
        self.insert.prepare(query, rows)?;
        self.batch.forget_bindings();
        self.single.forget_bindings();
        Ok(())
    }

    /// Inserts the rows of the current chunk of the source and moves on to the next one.
    pub fn copy_chunk(&mut self, connection: &Connection, bound: &BoundCopy) -> Result<Progress> {
        let started = Instant::now();
        let rows = self.source.chunk_rows();
        if let Some(chunk) = self.source.take_chunk() {
            self.insert_chunk(&chunk, rows, connection, bound)?;
        }

        let completed = !self.source.next_chunk()?;
        if !completed {
            let batch_rows = bound.options.batch_rows(self.source.chunk_rows());
            if batch_rows != self.insert.rows {
                self.prepare(bound, batch_rows)?;
                self.insert.describe_parameters()?;
            }
        }

        let (measured_rows, since) = if completed {
            (self.inserted, self.started)
        } else {
            (rows as u64, started)
        };
        let millis = |since: Instant| since.elapsed().as_millis() as f64;
        Ok(Progress {
            completed,
            rows: self.inserted,
            elapsed_seconds: millis(self.started) / 1000.0,
            rows_per_second: measured_rows as f64 / millis(since) * 1000.0,
            create_table: if completed { self.create_table.take() } else { None },
        })
    }

    fn insert_chunk(
        &mut self,
        chunk: &DataChunk<'_>,
        rows: usize,
        connection: &Connection,
        bound: &BoundCopy,
    ) -> Result<()> {
        let quirks = &bound.quirks;
        let width = self.source.columns().len();
        let columns: Vec<_> = (0..width)
            .map(|index| column_params(chunk, index, quirks))
            .collect::<Result<_>>()?;

        let mut next = 0;
        while next < rows {
            let batch_rows = self.insert.rows.min(rows - next);
            if self.batch.len() != self.insert.rows * width {
                self.batch.resize(self.insert.rows * width);
            }
            for row in 0..batch_rows {
                for (index, column) in columns.iter().enumerate() {
                    self.batch.set(row * width + index, column(next + row)?);
                }
            }
            self.insert_batch(bound, batch_rows, width)?;
            next += batch_rows;

            self.inserted += batch_rows as u64;
            self.inserted_in_transaction += batch_rows as u64;
            let limit = bound.options.max_records_in_transaction;
            if limit > 0 && self.inserted_in_transaction > limit {
                self.transaction.commit_part(connection)?;
                self.inserted_in_transaction = 0;
            }
        }
        Ok(())
    }

    /// Inserts the first `rows` rows of the batch. The last rows of a chunk can need another statement.
    fn insert_batch(&mut self, bound: &BoundCopy, rows: usize, width: usize) -> Result<()> {
        if rows == self.insert.rows {
            return self.insert.execute(&mut self.batch, &bound.quirks);
        }

        self.batch.resize(rows * width);
        let statement_rows = bound.options.batch_rows(rows);
        self.prepare(bound, statement_rows)?;
        self.insert
            .expected_types
            .resize(statement_rows * width, SQL_UNKNOWN_TYPE);
        if statement_rows > 1 {
            return self.insert.execute(&mut self.batch, &bound.quirks);
        }
        for row in 0..rows {
            for index in 0..width {
                self.single.set(index, self.batch.take(row * width + index));
            }
            self.insert.execute(&mut self.single, &bound.quirks)?;
        }
        Ok(())
    }
}

fn create_table(statement: &Statement, options: &CopyOptions, columns: &[SourceColumn]) -> Result<String> {
    let query = create_table_statement(options, columns)?;
    // SAFETY: no parameters are bound.
    unsafe { statement.execute_direct(&query) }
        .map_err(|ret| statement.error(format!("'SQLExecDirectW' failed, query: '{query}'"), ret))?;
    Ok(query)
}

struct Insert {
    statement: ConnectionStatement,
    query: String,
    /// How many rows it inserts at once.
    rows: usize,
    expected_types: Vec<SQLSMALLINT>,
}

impl Insert {
    fn new(statement: ConnectionStatement) -> Self {
        Self {
            statement,
            query: String::new(),
            rows: 0,
            expected_types: Vec::new(),
        }
    }

    /// The parameters that were bound have to be bound again afterwards.
    fn prepare(&mut self, query: String, rows: usize) -> Result<()> {
        self.statement.prepare(&query).map_err(|ret| {
            self.statement
                .error(format!("'SQLPrepare' failed, query: '{query}'"), ret)
        })?;
        self.query = query;
        self.rows = rows;
        Ok(())
    }

    fn describe_parameters(&mut self) -> Result<()> {
        self.expected_types = expected_types(&self.statement, &self.query)?;
        Ok(())
    }

    fn execute(&self, params: &mut ParamSet, quirks: &Quirks) -> Result<()> {
        let Self { statement, query, .. } = self;
        params.expect_types(&self.expected_types, quirks, query)?;
        // SAFETY: both parameter sets of the copier live next to the statement. Bindings end before the driver could
        // read stale ones: resizing a set and preparing another query make the sets bind again.
        unsafe { params.bind(statement, quirks, query)? };
        // Some drivers cannot end a transaction while the cursor of the last execution is open.
        statement
            .close_cursor()
            .map_err(|ret| statement.error(format!("'SQLFreeStmt' with SQL_CLOSE failed, query: '{query}'"), ret))?;
        // SAFETY: the bound parameters are live, and `params` is borrowed exclusively.
        unsafe { statement.execute() }
            .map_err(|ret| statement.error(format!("'SQLExecute' failed, query: '{query}'"), ret))
    }
}
