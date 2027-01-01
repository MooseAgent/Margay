//! flow arrivals: sizes from a flow size distribution, starts as a Poisson process at
//! every host. integers only, so a workload is the same on every machine. `presets` has
//! published distributions. or read from a connection matrix

use super::FormatError;
use super::checks::check_range;
use super::random::Random;
use super::rate::Rate;
use crate::kernel::{Duration, Time};

/// probabilities are in parts of this
const WHOLE: u32 = 10_000;
/// no flow is larger: 2^50 bytes
const LARGEST: u64 = 1 << 50;

/// CDF of flow sizes: of every 10,000 flows, `.1` have `.0` bytes or fewer. linear
/// between two points
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FlowSizeCdf<'a>(&'a [(u64, u32)]);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum CdfError {
    /// the first point is not at 0 of 10,000, or the last not at 10,000
    Ends,
    /// a point is not above the one before it, in bytes and in flows
    Order,
    /// a size is above 2^50 bytes
    Large,
}

impl std::fmt::Display for CdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            CdfError::Ends => "a CDF of flow sizes that does not go from 0 to 10,000",
            CdfError::Order => "a CDF of flow sizes whose points do not rise",
            CdfError::Large => "a flow size above 2^50 bytes",
        })
    }
}

impl std::error::Error for CdfError {}

impl FlowSizeCdf<'static> {
    /// points read from a published file. a test checks each preset with `new`
    pub(crate) const fn read(points: &'static [(u64, u32)]) -> FlowSizeCdf<'static> {
        FlowSizeCdf(points)
    }
}

impl<'a> FlowSizeCdf<'a> {
    pub fn points(&self) -> &'a [(u64, u32)] {
        self.0
    }

    pub fn new(points: &'a [(u64, u32)]) -> Result<FlowSizeCdf<'a>, CdfError> {
        let ends = (points.first(), points.last());
        if !matches!(ends, (Some((_, 0)), Some((_, WHOLE)))) {
            return Err(CdfError::Ends);
        }
        let rising = |pair: &[(u64, u32)]| pair[0].0 < pair[1].0 && pair[0].1 < pair[1].1;
        if !points.windows(2).all(rising) {
            return Err(CdfError::Order);
        }
        match points.iter().all(|(bytes, _)| *bytes <= LARGEST) {
            true => Ok(FlowSizeCdf(points)),
            false => Err(CdfError::Large),
        }
    }

    /// 20,000 times the mean size in bytes. a whole number, where the mean may not be
    fn weight(&self) -> u128 {
        let part = |pair: &[(u64, u32)]| {
            u128::from(pair[0].0 + pair[1].0) * u128::from(pair[1].1 - pair[0].1)
        };
        self.0.windows(2).map(part).sum()
    }

    /// in bytes, rounded down. a sample is cut to whole bytes and has 1 at least, so the mean
    /// of samples is up to 1 byte off
    pub fn mean(&self) -> u64 {
        (self.weight() / u128::from(2 * WHOLE)) as u64
    }

    /// the size at probability `share` in 2^64. never 0 bytes
    pub fn quantile(&self, share: u64) -> u64 {
        // a point's flows of 10,000, in 2^64
        let scaled = |flows: u32| (u128::from(flows) << 64) / u128::from(WHOLE);
        let share = u128::from(share);
        let above = self.0.partition_point(|(_, flows)| scaled(*flows) <= share);
        let ((less, below), (more, over)) = (self.0[above - 1], self.0[above]);
        let (below, over) = (scaled(below), scaled(over));
        let between = u128::from(more - less) * (share - below) / (over - below);
        (less + between as u64).max(1)
    }

    pub fn sample(&self, random: &mut Random) -> u64 {
        self.quantile(random.next())
    }
}

/// a time from the exponential distribution of mean `mean`, by von Neumann's method
/// (1951), which compares uniform numbers and takes no logarithm: a first number is
/// kept if the falling run it starts has odd length, and every run of even length adds
/// one mean. a time past 2^64 ps is given as the longest there is
pub fn exponential(mean: Duration, random: &mut Random) -> Duration {
    let mut means = 0u128;
    loop {
        let first = random.next();
        let (mut last, mut odd) = (first, true);
        loop {
            let next = random.next();
            if next >= last {
                break;
            }
            (last, odd) = (next, !odd);
        }
        if odd {
            let part = (u128::from(mean.as_ps()) * u128::from(first)) >> 64;
            let time = u128::from(mean.as_ps()) * means + part;
            return Duration::from_ps(u64::try_from(time).unwrap_or(u64::MAX));
        }
        means += 1;
    }
}

/// a number from the lognormal distribution of mean 1. `sigma`: the standard deviation of its
/// logarithm, up to 10
#[track_caller]
pub fn lognormal(sigma: f64, random: &mut Random) -> f64 {
    check_range("sigma", sigma, 0.0..=10.0);
    // a normal number: a point of the plane, by the square of its distance, which is
    // exponential, and its direction, which is that of a point in the unit circle
    let one = Duration::from_ps(1 << 40);
    let square = 2.0 * exponential(one, random).as_ps() as f64 / one.as_ps() as f64;
    let (x, length) = loop {
        let [x, y] = [(); 2].map(|()| 2.0 * uniform(random) - 1.0);
        let length = x * x + y * y;
        if length > 0.0 && length <= 1.0 {
            break (x, length);
        }
    };
    let normal = x * (square / length).sqrt();
    exp(sigma * normal - sigma * sigma / 2.0)
}

fn uniform(random: &mut Random) -> f64 {
    (random.next() >> 11) as f64 / (1u64 << 53) as f64
}

/// by its series and squares, which gives the same bits on every machine
fn exp(x: f64) -> f64 {
    let small = x / 1024.0;
    let series = 1.0 + small * (1.0 + small / 2.0 * (1.0 + small / 3.0 * (1.0 + small / 4.0)));
    (0..10).fold(series, |power, _| power * power)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Arrival {
    /// start time
    pub start: Time,
    /// host number
    pub src: u32,
    pub dst: u32,
    /// payload bytes
    pub size: u64,
}

/// stream of a host's arrivals
const ARRIVALS: u32 = u32::MAX - 1;

/// flows that start before `until`, in order of time. every one of `hosts` hosts is a
/// Poisson source of flows with sizes from `sizes`, each to a host drawn evenly from the
/// others. `offered` is what a host's flows ask for together, in payload. nothing with one
/// host, or no load
pub fn poisson(
    seed: u64,
    hosts: u32,
    sizes: FlowSizeCdf,
    offered: Rate,
    until: Time,
) -> Vec<Arrival> {
    // 20,000 mean sizes, times 8 bits and 10^12 ps, over 20,000 times the bits a second
    // asked for: the mean time between two flows of a host
    let asked = u128::from(2 * WHOLE) * u128::from(offered.0);
    if hosts < 2 || asked == 0 {
        return Vec::new();
    }
    let between = sizes.weight() * 8_000_000_000_000 / asked;
    let between = Duration::from_ps(u64::try_from(between).unwrap_or(u64::MAX).max(1));
    let mut arrivals = Vec::new();
    for from in 0..hosts {
        let mut random = Random::new(seed, from, ARRIVALS);
        let mut start = Time::ZERO;
        loop {
            match start.checked_add(exponential(between, &mut random)) {
                Some(next) if next < until => start = next,
                _ => break,
            }
            // one of the others: numbers from `from` on stand for the host one above
            let other = random.below(u64::from(hosts - 1)) as u32;
            let to = other + u32::from(other >= from);
            let bytes = sizes.sample(&mut random);
            arrivals.push(Arrival {
                start,
                src: from,
                dst: to,
                size: bytes,
            });
        }
    }
    arrivals.sort_by_key(|arrival| (arrival.start, arrival.src));
    arrivals
}

/// the flows of a connection matrix, htsim's file format, by their starts and then in the order
/// of the file: `7->5 id 1 start 0 size 2000000`, with the start in us. an id is read and not
/// kept. anything else on a line, a trigger for one, is an error, and so is what is said twice
pub fn connection_matrix(text: &str) -> Result<Vec<Arrival>, FormatError> {
    let (mut arrivals, mut lines) = (Vec::new(), Vec::new());
    let (mut nodes, mut connections) = (None, None);
    for (number, line) in text.lines().enumerate() {
        let wrong = |word: &str| FormatError::at(number, word);
        let mut words = line.split_whitespace();
        let first = match words.next() {
            Some(word) if !word.starts_with('#') => word,
            _ => continue,
        };
        let mut value = |name: &str| words.next().ok_or_else(|| wrong(name));
        let count = |word: &str| word.parse::<u32>().map_err(|_| wrong(word));
        let header = match first {
            "Nodes" => Some(&mut nodes),
            "Connections" => Some(&mut connections),
            _ => None,
        };
        if let Some(header) = header {
            let before = header.replace(count(value(first)?)?);
            if before.is_some() || value("").is_ok() {
                return Err(wrong(first));
            }
            continue;
        }
        let (src, dst) = first.split_once("->").ok_or_else(|| wrong(first))?;
        let (src, dst) = (count(src)?, count(dst)?);
        let (mut id, mut at, mut size) = (None, None, None);
        while let Ok(name) = value("") {
            let word = value(name)?;
            let is_second = match name {
                "id" => id.replace(count(word)?).is_some(),
                "size" => {
                    let bytes = word.parse().ok().filter(|bytes| *bytes > 0u64);
                    size.replace(bytes.ok_or_else(|| wrong(word))?).is_some()
                }
                "start" => {
                    // infinity parses too
                    let times = 0.0..Time::MAX.as_ps() as f64;
                    let ps = word.parse::<f64>().ok().map(|us| us * 1e6);
                    let ps = ps.filter(|ps| times.contains(ps));
                    let ps = ps.ok_or_else(|| wrong(word))? as u64;
                    at.replace(Time::from_ps(ps)).is_some()
                }
                _ => true,
            };
            if is_second {
                return Err(wrong(name));
            }
        }
        arrivals.push(Arrival {
            start: at.ok_or_else(|| wrong("no start"))?,
            src,
            dst,
            size: size.ok_or_else(|| wrong("no size"))?,
        });
        lines.push((number, first));
    }
    // it can come after them
    if let Some(nodes) = nodes {
        let is_none = |flow: &Arrival| flow.src >= nodes || flow.dst >= nodes;
        if let Some(at) = arrivals.iter().position(is_none) {
            return Err(FormatError::at(lines[at].0, lines[at].1));
        }
    }
    if connections.is_some_and(|given| given as usize != arrivals.len()) {
        let word = format!("{} connections, not as many as it says", arrivals.len());
        return Err(FormatError::whole(&word));
    }
    arrivals.sort_by_key(|arrival| arrival.start);
    Ok(arrivals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_are_checked() {
        assert_eq!(FlowSizeCdf::new(&[]), Err(CdfError::Ends));
        assert_eq!(FlowSizeCdf::new(&[(0, 1), (9, WHOLE)]), Err(CdfError::Ends));
        assert_eq!(FlowSizeCdf::new(&[(0, 0), (9, 9_999)]), Err(CdfError::Ends));
        let flat = [(0, 0), (5, 5_000), (5, WHOLE)];
        assert_eq!(FlowSizeCdf::new(&flat), Err(CdfError::Order));
        let back = [(0, 0), (5, 5_000), (9, 5_000), (10, WHOLE)];
        assert_eq!(FlowSizeCdf::new(&back), Err(CdfError::Order));
        let large = [(0, 0), ((1 << 50) + 1, WHOLE)];
        assert_eq!(FlowSizeCdf::new(&large), Err(CdfError::Large));
        assert!(FlowSizeCdf::new(&[(0, 0), (1 << 50, WHOLE)]).is_ok());
    }

    /// between two points sizes are spread evenly. half the flows here are below 1,000
    /// bytes, so a quarter are below 500, and three quarters below 2,000
    #[test]
    fn a_size_lies_between_its_two_points() {
        let sizes = FlowSizeCdf::new(&[(0, 0), (1_000, 5_000), (3_000, WHOLE)]).unwrap();
        assert_eq!(sizes.quantile(0), 1);
        assert_eq!(sizes.quantile(1 << 62), 500);
        assert_eq!(sizes.quantile(1 << 63), 1_000);
        assert_eq!(sizes.quantile(3 << 62), 2_000);
        assert_eq!(sizes.quantile(u64::MAX), 2_999);
        assert_eq!(sizes.mean(), 1_250);
    }

    #[test]
    fn a_connection_matrix_is_read_in_full_or_not_at_all() {
        let read = |text: &str| connection_matrix(text).map_err(|error| (error.line, error.word));
        let text = "Nodes 4\nConnections 2\n# one flow and one more\n\
                    3->1 id 7 start 0.5 size 2000\n\n0->3 start 12 size 1\n";
        let flow = |us: f64, src, dst, size| Arrival {
            start: Time::ZERO + Duration::from_ps((us * 1e6) as u64),
            src,
            dst,
            size,
        };
        assert_eq!(
            read(text),
            Ok(vec![flow(0.5, 3, 1, 2_000), flow(12.0, 0, 3, 1)])
        );
        let stops =
            |text: &str, line, word: &str| assert_eq!(read(text), Err((line, word.to_owned())));
        stops("Nodes 4\n4->1 start 0 size 1", Some(2), "4->1");
        stops("0->1 start 0", Some(1), "no size");
        stops("0->1 size 1", Some(1), "no start");
        stops("0->1 size", Some(1), "size");
        stops("0->1 start 0 size 0", Some(1), "0");
        for start in ["-1", "inf", "NaN", "18446744073710"] {
            stops(&format!("0->1 start {start} size 1"), Some(1), start);
        }
        stops("0->1 start 0 size 1 size 2", Some(1), "size");
        stops("0->4 start 0 size 1\nNodes 4", Some(1), "0->4");
        stops("Nodes 4\nNodes 5", Some(2), "Nodes");
        stops("Nodes 4 5", Some(1), "Nodes");
        stops("0->1 id 1 trigger 1 size 1", Some(1), "trigger");
        stops("trigger id 1 oneshot", Some(1), "trigger");
        stops(
            "Connections 2\n0->1 start 0 size 1",
            None,
            "1 connections, not as many as it says",
        );
    }

    /// of 100,000 numbers with a sigma of 0.6: the mean is 1, half are below e^-0.18, which is
    /// 0.8353, and 15.87% are above e^0.42 = 1.5220, one sigma from there
    #[test]
    fn numbers_are_lognormal() {
        let mut random = Random::new(1, 0, 0);
        let numbers: Vec<f64> = (0..100_000).map(|_| lognormal(0.6, &mut random)).collect();
        let mean = numbers.iter().sum::<f64>() / 1e5;
        assert!((mean - 1.0).abs() < 0.01, "{mean}");
        for (number, below) in [(0.8353, 0.5), (1.5220, 0.8413)] {
            let share = numbers.iter().filter(|of| **of < number).count() as f64 / 1e5;
            assert!((share - below).abs() < 0.005, "{number}: {share}");
        }
    }

    /// 100,000 times from a mean of 1 us: the mean, and the mean square, which is twice
    /// the square of the mean. 36.79% are above the mean, which is 1/e
    #[test]
    fn times_are_exponential() {
        let mut random = Random::new(7, 0, 0);
        let mean = Duration::from_us(1);
        let times = (0..100_000).map(|_| exponential(mean, &mut random).as_ps());
        let times: Vec<u64> = times.collect();
        let sum: u64 = times.iter().sum();
        let squares: u128 = times.iter().map(|ps| u128::from(*ps).pow(2)).sum();
        let above = times.iter().filter(|ps| **ps > 1_000_000).count();
        assert!(sum.abs_diff(100_000_000_000) < 1_000_000_000, "{sum}");
        let twice = 200_000_000_000_000_000u128;
        assert!(squares.abs_diff(twice) < twice / 50, "{squares}");
        assert!(above.abs_diff(36_788) < 500, "{above}");
    }
}
