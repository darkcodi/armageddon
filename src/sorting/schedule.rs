// Same scheduling rules as the old Categorizer's collector. All times are
// seconds on the sample session's clock, driven by egui's monotonic time.
pub(crate) const LIMIT: usize = 25;
const DEBOUNCE: f64 = 20.;
const COOLDOWN: f64 = 300.;
const FAST_COOLDOWN: f64 = 30.;

pub(crate) struct Pending {
    pub id: usize,
    pub target: usize,
    pub arrived: f64,
    pub fast_lane: bool,
}

pub(crate) fn deadline(queue: &[Pending], last_run: Option<f64>) -> Option<f64> {
    let first = queue.first()?;
    let batch = &queue[..queue.len().min(LIMIT)];
    let cooldown = if batch.iter().any(|e| e.fast_lane) {
        FAST_COOLDOWN
    } else {
        COOLDOWN
    };
    let available = last_run.map_or(first.arrived, |last| last + cooldown);
    // Only a batch that fills *after* cooldown bypasses the initial wait.
    if batch.len() == LIMIT && batch[LIMIT - 1].arrived >= available {
        return Some(batch[LIMIT - 1].arrived);
    }
    Some((first.arrived + DEBOUNCE).max(available))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(arrived: f64) -> Pending {
        Pending {
            id: 0,
            target: 0,
            arrived,
            fast_lane: false,
        }
    }

    #[test]
    fn later_events_do_not_reset_the_first_deadline() {
        assert_eq!(deadline(&[], Some(0.)), None);
        let mut queue = [event(5.), event(19.)];
        assert_eq!(deadline(&queue, None), Some(25.));
        assert_eq!(deadline(&queue, Some(0.)), Some(300.));
        queue[1].fast_lane = true;
        assert_eq!(deadline(&queue, Some(0.)), Some(30.));
        queue[0].arrived = 15.;
        assert_eq!(deadline(&queue, Some(0.)), Some(35.));
    }

    #[test]
    fn a_full_batch_can_skip_debounce_but_never_cooldown() {
        let mut queue: Vec<_> = (0..LIMIT).map(|_| event(10.)).collect();
        assert_eq!(deadline(&queue, None), Some(10.));
        assert_eq!(deadline(&queue, Some(0.)), Some(300.));
        queue.push(Pending {
            fast_lane: true,
            ..event(11.)
        });
        assert_eq!(deadline(&queue, Some(0.)), Some(300.));
        queue[LIMIT - 1].arrived = 300.;
        assert_eq!(deadline(&queue[..LIMIT], Some(0.)), Some(300.));
    }
}
