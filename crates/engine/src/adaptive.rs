/// Connection count for one ranged download, up to a user ceiling.
///
/// A transfer opens a useful number of connections at once and then checks
/// whether more help. Each decision averages two one-second samples. A trial that
/// does not pay for itself is undone, and repeated failures are tried less often.
/// Existing responses always drain normally.
pub(crate) struct Controller {
    ceiling: usize,
    limit: usize,
    samples: Vec<f64>,
    baseline: Option<f64>,
    trial: Option<(f64, usize)>,
    cooldown: u8,
    regressions: u8,
    failed_trials: u8,
}
/// Enough to hide one slow connection without surprising a small server.
const START: usize = 4;

impl Controller {
    pub(crate) fn new(ceiling: usize) -> Self {
        let ceiling = ceiling.clamp(1, 8);
        Self {
            ceiling,
            limit: ceiling.min(START),
            samples: Vec::with_capacity(2),
            baseline: None,
            trial: None,
            cooldown: 0,
            regressions: 0,
            failed_trials: 0,
        }
    }
    pub(crate) fn limit(&self) -> usize {
        self.limit
    }
    /// The server asked for less. Begin again from one connection.
    pub(crate) fn throttle(&mut self) {
        self.limit = 1;
        self.reset(15);
    }
    /// One connection broke. That is weak evidence, so give up one slot, not all.
    pub(crate) fn back_off(&mut self) {
        self.limit = (self.limit - 1).max(1);
        self.reset(3);
    }
    fn reset(&mut self, cooldown: u8) {
        self.samples.clear();
        self.baseline = None;
        self.trial = None;
        self.cooldown = self.cooldown.max(cooldown);
        self.regressions = 0;
    }
    pub(crate) fn sample(&mut self, rate: f64) {
        if !rate.is_finite() || rate < 0.0 {
            return;
        }
        self.samples.push(rate);
        if self.samples.len() < 2 {
            return;
        }
        let rate = (self.samples[0] + self.samples[1]) / 2.0;
        self.samples.clear();
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return;
        }
        if let Some((base, previous)) = self.trial.take() {
            if rate < base * 1.10 {
                self.limit = previous;
                self.baseline = Some(base);
                self.cooldown = 5 << self.failed_trials;
                self.failed_trials = (self.failed_trials + 1).min(4);
            } else {
                self.failed_trials = 0;
                self.baseline = Some(rate);
                self.grow(rate);
            }
            return;
        }
        if self.baseline.is_some_and(|base| rate < base * 0.8) {
            self.regressions += 1;
            if self.regressions >= 2 {
                self.limit = self.limit.saturating_sub(1).max(1);
                self.baseline = None;
                self.cooldown = 3;
                self.regressions = 0;
            }
            return;
        }
        self.regressions = 0;
        self.baseline = Some(rate);
        self.grow(rate);
    }
    fn grow(&mut self, rate: f64) {
        if rate > 0.0 && self.limit < self.ceiling {
            self.trial = Some((rate, self.limit));
            self.limit = (self.limit * 2).min(self.ceiling);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn feed(controller: &mut Controller, rates: &[f64]) {
        for rate in rates {
            controller.sample(*rate);
        }
    }
    #[test]
    fn starts_useful_and_never_exceeds_the_ceiling() {
        for (ceiling, start) in [(1, 1), (2, 2), (4, 4), (8, 4), (99, 4)] {
            assert_eq!(Controller::new(ceiling).limit(), start);
        }
        let mut controller = Controller::new(4);
        for _ in 0..100 {
            controller.sample(controller.limit() as f64 * 100.0);
            assert!((1..=4).contains(&controller.limit()));
        }
    }
    #[test]
    fn keeps_eight_only_when_they_are_faster() {
        let mut faster = Controller::new(8);
        feed(&mut faster, &[400., 400.]);
        assert_eq!(faster.limit(), 8);
        feed(&mut faster, &[800., 800.]);
        assert_eq!(faster.limit(), 8);

        let mut full_line = Controller::new(8);
        feed(&mut full_line, &[400., 400., 400., 400.]);
        assert_eq!(full_line.limit(), 4);
    }
    #[test]
    fn a_full_line_is_tested_less_and_less_often() {
        let mut controller = Controller::new(8);
        let mut trials = 0;
        let mut previous = controller.limit();
        // Ten minutes of one-second samples on a line that is already full.
        for _ in 0..600 {
            controller.sample(1000.);
            if controller.limit() > previous {
                trials += 1;
            }
            previous = controller.limit();
        }
        assert!((3..=8).contains(&trials), "{trials}");
    }
    #[test]
    fn a_rejection_holds_one_connection_but_a_broken_one_costs_one_slot() {
        let mut controller = Controller::new(4);
        controller.back_off();
        assert_eq!(controller.limit(), 3);
        controller.throttle();
        for _ in 0..30 {
            controller.sample(1000.0);
            assert_eq!(controller.limit(), 1);
        }
        // Losing another connection must not shorten the server's quiet period.
        controller.throttle();
        controller.back_off();
        for _ in 0..30 {
            controller.sample(1000.0);
            assert_eq!(controller.limit(), 1);
        }
        feed(&mut controller, &[1000., 1000.]);
        assert_eq!(controller.limit(), 2);
    }
    #[test]
    fn sustained_regression_reduces_admission_without_canceling_leases() {
        let mut controller = Controller::new(2);
        feed(&mut controller, &[200., 200.]);
        assert_eq!(controller.limit(), 2);
        feed(&mut controller, &[80.; 4]);
        assert_eq!(controller.limit(), 1);
    }
}
