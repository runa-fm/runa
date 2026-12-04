//! Text utilities.

#[derive(Debug, Default)]
pub(crate) struct StrBuffer {
    data: String,
    offset: Vec<u32>,
}

impl StrBuffer {
    pub(crate) fn from_iter<I, S>(iter: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();

        let mut data = String::with_capacity(lower * 12);
        let mut offset = Vec::with_capacity(lower);

        for s in iter {
            let s = s.as_ref();
            offset.push(data.len() as u32);
            data.push_str(s);
        }
        Self { data, offset }
    }

    pub(crate) const fn len(&self) -> usize {
        self.offset.len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &str> {
        (0..self.len()).map(move |i| self.get(i))
    }

    pub(crate) fn get(&self, index: usize) -> &str {
        let start = self.offset[index] as usize;
        let end = self
            .offset
            .get(index + 1)
            .map(|&v| v as usize)
            .unwrap_or(self.data.len());
        &self.data[start..end]
    }

    pub(crate) fn with_capacity(entries: usize, bytes: usize) -> Self {
        Self {
            data: String::with_capacity(bytes),
            offset: Vec::with_capacity(entries),
        }
    }

    pub(crate) fn push(&mut self, s: &str) -> bool {
        let Ok(off) = u32::try_from(self.data.len()) else {
            return false;
        };

        if self.data.len().saturating_add(s.len()) > u32::MAX as usize {
            return false;
        }

        self.offset.push(off);
        self.data.push_str(s);
        true
    }

    pub(crate) const fn bytes_len(&self) -> usize {
        self.data.len()
    }
}
