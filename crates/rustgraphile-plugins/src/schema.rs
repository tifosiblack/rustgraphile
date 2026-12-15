//! Schema switches. Each one sets [`SchemaOptions`] fields in [`Plugin::configure`], so it is
//! switched on or off like any other plugin.

use rustgraphile_schema::filter::FilterConfig;
use rustgraphile_schema::{Plugin, RateLimitsOptions, SchemaOptions};

/// Filter arguments on connections, with the operator inputs. `config` holds the operators and
/// how `null` and `{}` are handled.
#[derive(Debug, Clone, Default)]
pub struct ConnectionFilter {
    pub config: FilterConfig,
}

impl Plugin for ConnectionFilter {
    fn name(&self) -> &'static str {
        "filter"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        // Filter plugins added before this one, such as `fulltext-filter`, are kept.
        let kept: Vec<_> = options
            .filter
            .plugins
            .iter()
            .filter(|p| !self.config.plugins.iter().any(|q| q.name() == p.name()))
            .cloned()
            .collect();
        options.filter = FilterConfig {
            enabled: true,
            ..self.config.clone()
        };
        options.filter.plugins.extend(kept);
    }
}

/// `aggregates`, `groupedAggregates`, and ordering by related aggregates on connections.
#[derive(Debug, Clone, Copy, Default)]
pub struct PgAggregates;

impl Plugin for PgAggregates {
    fn name(&self) -> &'static str {
        "aggregates"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.aggregates = true;
    }
}

/// Ordering by a related row's columns, or by the count of a to-many relation.
#[derive(Debug, Clone, Copy, Default)]
pub struct PgOrderByRelated {
    /// Also offer `MIN` and `MAX` of each column over a to-many relation.
    pub column_aggregates: bool,
    /// How many relations to follow from the sorted table. 0 or 1 sorts by direct relations only.
    pub depth: usize,
}

impl Plugin for PgOrderByRelated {
    fn name(&self) -> &'static str {
        "order-by-related"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.order_by_related = true;
        options.order_by_related_column_aggregates = self.column_aggregates;
        options.order_by_related_depth = self.depth;
    }
}

/// Caps `first` on root connections and sets their default page size, from the
/// `@maxRecordsPerPage` and `@defaultRecordsPerPage` tags, as `@haathie/postgraphile-reasonable-limits` does.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReasonableLimits;

impl Plugin for ReasonableLimits {
    fn name(&self) -> &'static str {
        "reasonable-limits"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.reasonable_limits = true;
    }
}

/// Rate limits on root fields, connections, mutations and columns, as `@haathie/postgraphile-rate-limits`
/// does. The server creates the counter table at startup.
#[derive(Debug, Clone, Default)]
pub struct RateLimits {
    pub options: RateLimitsOptions,
}

impl Plugin for RateLimits {
    fn name(&self) -> &'static str {
        "rate-limits"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.rate_limits = Some(self.options.clone());
    }
}

/// Bulk create, update and delete mutations, as `@graphile-contrib`'s fancy-mutations plugin adds them.
#[derive(Debug, Clone, Copy, Default)]
pub struct FancyMutations;

impl Plugin for FancyMutations {
    fn name(&self) -> &'static str {
        "fancy-mutations"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.bulk_mutations = true;
    }
}
