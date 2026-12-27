//! SQL generation and execution for reads and writes.

mod exec;
mod param;
mod plan;

pub use exec::{
    DbError, ExecError, combine_reads, describe, execute, execute_columns, run_prepared,
};
pub use param::Param;
pub use plan::{
    AggregateCondition, AggregateFunction, Assignment, COLUMN_AGGREGATES, CallArg,
    ConflictBehavior, ConnectionArgs, Filter, FunctionCall, GroupKey, Grouping, Having,
    IncludeArchived, Op, OrderKey, Page, PlanError, Position, Quantifier, Query, RelatedOrder,
    RelatedSort, Selection, plan_bulk_create, plan_bulk_delete, plan_bulk_fetch, plan_bulk_update,
    plan_by_key, plan_connection, plan_connection_with, plan_create, plan_delete,
    plan_delete_children, plan_deletion_visible, plan_function, plan_function_connection,
    plan_row_visible, plan_rows, plan_update, text_output,
};
