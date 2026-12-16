//! Playlist indices in playback order. Changing the order never touches the audio sink.
pub struct Queue {
    pub playlist: usize,
    pub shuffle: bool,
    order: Vec<usize>,
    pos: usize,
    // If the playing row was removed, pos points at its successor.
    detached: bool,
    rng: u64,
}

impl Queue {
    pub fn new(seed: u64) -> Self {
        Self {
            playlist: 0,
            shuffle: false,
            order: Vec::new(),
            pos: 0,
            detached: false,
            rng: seed | 1,
        }
    }

    pub fn current(&self) -> Option<(usize, usize)> {
        if self.detached {
            return None;
        }
        self.order.get(self.pos).map(|&i| (self.playlist, i))
    }

    pub fn upcoming(&self) -> impl Iterator<Item = usize> + '_ {
        self.order.iter().skip(self.pos + usize::from(!self.detached)).copied()
    }

    fn mix(&mut self, from: usize) {
        for i in (from + 1..self.order.len()).rev() {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            let j = from + (self.rng % (i + 1 - from) as u64) as usize;
            self.order.swap(i, j);
        }
        // Avoid leaving a short queue in exactly the original order.
        if self.order.len() > from + 1 && self.order.is_sorted() {
            self.order.swap(from, from + 1);
        }
    }

    pub fn start(&mut self, playlist: usize, len: usize, start: Option<usize>) {
        self.playlist = playlist;
        self.order = (0..len).collect();
        self.detached = false;
        self.pos = start.unwrap_or(0);
        if self.shuffle {
            if let Some(i) = start {
                self.order.swap(0, i);
            }
            self.mix(usize::from(start.is_some()));
            self.pos = 0;
        }
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        if let Some((pl, i)) = self.current() {
            self.start(pl, self.order.len(), Some(i));
        } else if self.detached {
            let next = self.order.get(self.pos).copied();
            self.start(self.playlist, self.order.len(), None);
            if !self.shuffle {
                self.pos = next.unwrap_or(self.order.len());
            }
            self.detached = true;
        }
    }

    pub fn advance(&mut self, dir: i32, wrap: bool) -> bool {
        let n = self.order.len() as i32;
        let next = self.pos as i32 + dir - i32::from(self.detached && dir > 0);
        if n == 0 || (!wrap && !(0..n).contains(&next)) {
            return false;
        }
        if next == n && self.shuffle && n > 1 {
            let last = self.order[self.order.len() - 1];
            self.mix(0);
            if self.order[0] == last {
                self.order.swap(0, 1);
            }
        }
        self.pos = next.rem_euclid(n) as usize;
        self.detached = false;
        true
    }

    pub fn extend_to(&mut self, playlist: usize, len: usize) {
        if self.playlist == playlist && (self.detached || !self.order.is_empty()) {
            self.order.extend(self.order.len()..len);
        }
    }

    pub fn remove(&mut self, playlist: usize, i: usize) {
        if self.playlist != playlist {
            return;
        }
        let Some(at) = self.order.iter().position(|&x| x == i) else {
            return;
        };
        self.order.remove(at);
        for x in &mut self.order {
            if *x > i {
                *x -= 1;
            }
        }
        if at < self.pos {
            self.pos -= 1;
        } else if at == self.pos {
            self.detached = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_keeps_current_then_restores_playlist_order() {
        for seed in 1..50 {
            for i in 0..8 {
                let mut q = Queue::new(seed);
                q.start(2, 8, Some(i));
                q.toggle_shuffle();
                assert_eq!(q.current(), Some((2, i)));
                assert!(!q.order.is_sorted());
                let mut sorted = q.order.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, (0..8).collect::<Vec<_>>());
                let next = q.upcoming().next().unwrap();
                assert!(q.advance(1, false));
                q.toggle_shuffle();
                assert_eq!(q.current(), Some((2, next)));
                assert!(q.advance(1, true));
                assert_eq!(q.current(), Some((2, (next + 1) % 8)));
            }
        }
    }

    #[test]
    fn shuffle_before_play_and_across_repeats() {
        let mut q = Queue::new(1);
        q.toggle_shuffle();
        assert!(!q.advance(1, true));
        q.start(1, 1, None);
        assert!(!q.advance(1, false));
        q.start(1, 5, Some(3));
        assert_eq!(q.current(), Some((1, 3)));
        for _ in 0..15 {
            let current = q.current();
            assert!(q.advance(1, true));
            assert_ne!(q.current(), current);
        }
    }

    #[test]
    fn edits_keep_indices_valid_and_do_not_skip_the_next_song() {
        let mut q = Queue::new(1);
        q.start(2, 3, Some(1));
        q.extend_to(2, 4);
        q.remove(1, 0);
        q.remove(2, 0);
        assert_eq!(q.current(), Some((2, 0)));
        q.remove(2, 0);
        assert_eq!(q.current(), None);
        assert!(q.advance(1, false));
        assert_eq!(q.current(), Some((2, 0)));
        assert!(q.advance(1, false));
        assert!(!q.advance(1, false));
        q.remove(2, 1);
        assert!(!q.advance(1, false));
    }
}
