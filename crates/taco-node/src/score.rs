//! Scoring of offers (spec 7.1): a swappable strategy over the factors of an offer, and the
//! bidding profiles that choose the weights (spec 7.2).

use serde::{Deserialize, Serialize};
use taco_policy::PowerState;

/// The facts an offer is scored on, as the offering node states them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Factors {
    /// The node holds a built `target/` for the project.
    pub warm_cache: bool,
    pub cores: u32,
    /// Share of cores busy, 0.0 to 1.0.
    pub load: f64,
    pub power: PowerState,
    /// Data to move to the node before the task can start.
    pub transfer_mb: f64,
    /// Share of the last day the node was reachable.
    pub availability: f64,
}

/// A score with its parts, kept for the "why here" record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub total: f64,
    /// Name and weighted contribution of every factor, in the order they were counted.
    pub parts: Vec<(String, f64)>,
}

/// Pattern: Strategy. The scheduler holds one and never looks inside.
pub trait ScoringStrategy: Send + Sync {
    fn name(&self) -> &str;
    fn score(&self, factors: &Factors) -> Score;
}

/// Weights of the factors. Only their ratios matter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Weights {
    pub warm_cache: f64,
    /// Cores that are free: the cores times the idle share.
    pub capacity: f64,
    pub power_state: f64,
    pub transfer: f64,
    pub availability: f64,
}

impl Weights {
    /// The default: a warm `target/` outweighs every other factor alone (spec 7.1).
    pub fn standard() -> Self {
        Weights { warm_cache: 5.0, capacity: 2.0, power_state: 1.0, transfer: 1.0, availability: 1.0 }
    }
}

/// The weighted sum of normalised factors, each between 0 and 1.
pub struct WeightedScoring {
    pub weights: Weights,
}

/// Cores past this count do not make a machine look faster to the score.
const CORES_CAP: f64 = 32.0;
/// A transfer of this size scores zero.
const TRANSFER_CAP_MB: f64 = 500.0;

impl ScoringStrategy for WeightedScoring {
    fn name(&self) -> &str {
        "weighted"
    }

    fn score(&self, f: &Factors) -> Score {
        let w = &self.weights;
        let free = (f64::from(f.cores).min(CORES_CAP) / CORES_CAP) * (1.0 - f.load.clamp(0.0, 1.0));
        let factors = [
            ("warm cache", w.warm_cache, if f.warm_cache { 1.0 } else { 0.0 }),
            ("free cores", w.capacity, free),
            ("power", w.power_state, if f.power == PowerState::Mains { 1.0 } else { 0.0 }),
            ("transfer", w.transfer, 1.0 - (f.transfer_mb / TRANSFER_CAP_MB).clamp(0.0, 1.0)),
            ("availability", w.availability, f.availability.clamp(0.0, 1.0)),
        ];
        let sum_w: f64 = factors.iter().map(|(_, w, _)| w).sum();
        let parts: Vec<(String, f64)> =
            factors.iter().map(|(n, w, v)| ((*n).to_owned(), if sum_w > 0.0 { w * v / sum_w } else { 0.0 })).collect();
        Score { total: parts.iter().map(|(_, c)| c).sum(), parts }
    }
}

/// A bidding profile (spec 7.2): the weights, and whether only stationary machines may bid.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BiddingProfile {
    pub name: String,
    pub weights: Weights,
    pub desktops_only: bool,
}

impl BiddingProfile {
    /// Speed first: free cores outweigh the warm cache and power is ignored.
    pub fn fastest() -> Self {
        BiddingProfile {
            name: "fastest".into(),
            weights: Weights { warm_cache: 3.0, capacity: 6.0, power_state: 0.0, transfer: 2.0, availability: 1.0 },
            desktops_only: false,
        }
    }

    /// Spare batteries: power outweighs the warm cache.
    pub fn save_battery() -> Self {
        BiddingProfile {
            name: "save battery".into(),
            weights: Weights { warm_cache: 3.0, capacity: 1.0, power_state: 8.0, transfer: 1.0, availability: 1.0 },
            desktops_only: false,
        }
    }

    /// Only desktops and servers bid; the weights are the standard ones.
    pub fn desktops_only() -> Self {
        BiddingProfile { name: "desktops only".into(), weights: Weights::standard(), desktops_only: true }
    }

    /// The profile used when the user chose none.
    pub fn standard() -> Self {
        BiddingProfile { name: "standard".into(), weights: Weights::standard(), desktops_only: false }
    }

    pub fn strategy(&self) -> WeightedScoring {
        WeightedScoring { weights: self.weights.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Factors {
        Factors {
            warm_cache: false,
            cores: 16,
            load: 0.0,
            power: PowerState::Mains,
            transfer_mb: 0.0,
            availability: 1.0,
        }
    }

    fn total(w: &Weights, f: &Factors) -> f64 {
        WeightedScoring { weights: w.clone() }.score(f).total
    }

    #[test]
    fn the_warm_cache_has_the_largest_default_weight() {
        let w = Weights::standard();
        assert!(w.warm_cache > w.capacity.max(w.power_state).max(w.transfer).max(w.availability));
    }

    #[test]
    fn a_warm_cache_beats_a_bigger_idle_machine_by_default() {
        let w = Weights::standard();
        let warm_small = Factors { warm_cache: true, cores: 4, load: 0.5, ..base() };
        let cold_big = Factors { cores: 32, ..base() };
        assert!(total(&w, &warm_small) > total(&w, &cold_big));
    }

    #[test]
    fn load_battery_transfer_and_availability_each_lower_the_score() {
        let w = Weights::standard();
        let ok = total(&w, &base());
        assert!(total(&w, &Factors { load: 0.9, ..base() }) < ok);
        assert!(total(&w, &Factors { power: PowerState::Battery, ..base() }) < ok);
        assert!(total(&w, &Factors { transfer_mb: 300.0, ..base() }) < ok);
        assert!(total(&w, &Factors { availability: 0.3, ..base() }) < ok);
    }

    #[test]
    fn the_parts_add_up_to_the_total_and_are_named() {
        let s = WeightedScoring { weights: Weights::standard() }.score(&Factors { warm_cache: true, ..base() });
        let sum: f64 = s.parts.iter().map(|(_, c)| c).sum();
        assert!((sum - s.total).abs() < 1e-12);
        assert_eq!(s.parts[0].0, "warm cache");
        assert!((s.parts[0].1 - 5.0 / 10.0).abs() < 1e-12, "{:?}", s.parts[0]);
        assert!(s.total <= 1.0);
    }

    #[test]
    fn zero_weights_do_not_divide_by_zero() {
        let w = Weights { warm_cache: 0.0, capacity: 0.0, power_state: 0.0, transfer: 0.0, availability: 0.0 };
        assert_eq!(total(&w, &base()), 0.0);
    }

    #[test]
    fn profiles_choose_different_weights() {
        let battery = Factors { power: PowerState::Battery, warm_cache: true, ..base() };
        let mains_cold = base();
        let std = BiddingProfile::standard();
        let save = BiddingProfile::save_battery();
        assert!(total(&std.weights, &battery) > total(&std.weights, &mains_cold));
        assert!(total(&save.weights, &battery) < total(&save.weights, &mains_cold));

        let fast = BiddingProfile::fastest();
        let busy_warm = Factors { warm_cache: true, load: 0.9, ..base() };
        let idle_cold = Factors { cores: 32, ..base() };
        assert!(total(&std.weights, &busy_warm) > total(&std.weights, &idle_cold));
        assert!(total(&fast.weights, &busy_warm) < total(&fast.weights, &idle_cold));

        assert!(BiddingProfile::desktops_only().desktops_only);
        assert!(!std.desktops_only);
    }
}
