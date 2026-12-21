//! 恢复布局专用的栈内联向量：免 `unsafe`，常见短表（<= N）零堆分配，serde 线格式与 `Vec<T>` 一致。

use core::{
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
    ops::{Deref, DerefMut},
};

/// 支持栈内联存储的 `Copy` 元素契约（提供未占用槽位的编译期占位值）。
pub trait InlineItem: Copy {
    const EMPTY: Self;
}

enum Storage<T: InlineItem, const N: usize> {
    Empty,
    Inline { len: u8, items: [T; N] },
    Heap(Vec<T>),
}

/// 最多内联保存 `N` 个元素的顺序容器；超出 `N` 时自动平滑退化到堆上 `Vec<T>`。
pub struct InlineVec<T: InlineItem, const N: usize>(Storage<T, N>);

impl<T: InlineItem, const N: usize> InlineVec<T, N> {
    pub const fn new() -> Self {
        const { assert!(N <= u8::MAX as usize) };
        Self(Storage::Empty)
    }

    pub fn from_slice(slice: &[T]) -> Self {
        if slice.is_empty() {
            Self::new()
        } else if slice.len() <= N {
            let mut items = [T::EMPTY; N];
            items[..slice.len()].copy_from_slice(slice);
            Self(Storage::Inline {
                len: slice.len() as u8,
                items,
            })
        } else {
            Self(Storage::Heap(slice.to_vec()))
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            Storage::Empty => &[],
            Storage::Inline { len, items } => &items[..usize::from(*len)],
            Storage::Heap(vec) => vec.as_slice(),
        }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        match &mut self.0 {
            Storage::Empty => &mut [],
            Storage::Inline { len, items } => &mut items[..usize::from(*len)],
            Storage::Heap(vec) => vec.as_mut_slice(),
        }
    }

    pub fn push(&mut self, value: T) {
        match &mut self.0 {
            Storage::Empty => {
                if N > 0 {
                    let mut items = [T::EMPTY; N];
                    items[0] = value;
                    self.0 = Storage::Inline { len: 1, items };
                } else {
                    self.0 = Storage::Heap(vec![value]);
                }
            }
            Storage::Inline { len, items } => {
                let count = usize::from(*len);
                if count < N {
                    items[count] = value;
                    *len += 1;
                } else {
                    let mut vec = Vec::with_capacity(N + 1);
                    vec.extend_from_slice(&items[..count]);
                    vec.push(value);
                    self.0 = Storage::Heap(vec);
                }
            }
            Storage::Heap(vec) => vec.push(value),
        }
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        match &mut self.0 {
            Storage::Empty => {}
            Storage::Inline { len, items } => {
                let count = usize::from(*len);
                let mut write = 0usize;
                for read in 0..count {
                    if keep(&items[read]) {
                        items[write] = items[read];
                        write += 1;
                    }
                }
                if write == 0 {
                    self.0 = Storage::Empty;
                } else {
                    *len = write as u8;
                }
            }
            Storage::Heap(vec) => {
                vec.retain(keep);
                if vec.is_empty() {
                    self.0 = Storage::Empty;
                }
            }
        }
    }
}

impl<T: InlineItem, const N: usize> Default for InlineVec<T, N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T: InlineItem, const N: usize> Clone for InlineVec<T, N> {
    #[inline]
    fn clone(&self) -> Self {
        Self(match &self.0 {
            Storage::Empty => Storage::Empty,
            Storage::Inline { len, items } => Storage::Inline {
                len: *len,
                items: *items,
            },
            Storage::Heap(vec) => Storage::Heap(vec.clone()),
        })
    }
}

impl<T: InlineItem, const N: usize> Deref for InlineVec<T, N> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T: InlineItem, const N: usize> DerefMut for InlineVec<T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T: InlineItem + PartialEq, const N: usize> PartialEq for InlineVec<T, N> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: InlineItem + Eq, const N: usize> Eq for InlineVec<T, N> {}

impl<T: InlineItem + Hash, const N: usize> Hash for InlineVec<T, N> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl<T: InlineItem + fmt::Debug, const N: usize> fmt::Debug for InlineVec<T, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl<T: InlineItem, const N: usize, const K: usize> From<[T; K]> for InlineVec<T, N> {
    #[inline]
    fn from(values: [T; K]) -> Self {
        Self::from_slice(&values)
    }
}

impl<T: InlineItem, const N: usize> From<Vec<T>> for InlineVec<T, N> {
    fn from(vec: Vec<T>) -> Self {
        if vec.is_empty() {
            Self::new()
        } else if vec.len() <= N {
            Self::from_slice(&vec)
        } else {
            Self(Storage::Heap(vec))
        }
    }
}

impl<T: InlineItem, const N: usize> Extend<T> for InlineVec<T, N> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for item in iter {
            self.push(item);
        }
    }
}

impl<T: InlineItem, const N: usize> FromIterator<T> for InlineVec<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut out = Self::new();
        out.extend(iter);
        out
    }
}

pub enum InlineIntoIter<T: InlineItem, const N: usize> {
    Empty,
    Inline { index: u8, len: u8, items: [T; N] },
    Heap(std::vec::IntoIter<T>),
}

impl<T: InlineItem, const N: usize> Iterator for InlineIntoIter<T, N> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        match self {
            Self::Empty => None,
            Self::Inline { index, len, items } => {
                if *index < *len {
                    let item = items[usize::from(*index)];
                    *index += 1;
                    Some(item)
                } else {
                    None
                }
            }
            Self::Heap(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match self {
            Self::Empty => 0,
            Self::Inline { index, len, .. } => usize::from(*len - *index),
            Self::Heap(iter) => iter.len(),
        };
        (len, Some(len))
    }
}

impl<T: InlineItem, const N: usize> IntoIterator for InlineVec<T, N> {
    type Item = T;
    type IntoIter = InlineIntoIter<T, N>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        match self.0 {
            Storage::Empty => InlineIntoIter::Empty,
            Storage::Inline { len, items } => InlineIntoIter::Inline {
                index: 0,
                len,
                items,
            },
            Storage::Heap(vec) => InlineIntoIter::Heap(vec.into_iter()),
        }
    }
}

impl<'a, T: InlineItem, const N: usize> IntoIterator for &'a InlineVec<T, N> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T: InlineItem, const N: usize> IntoIterator for &'a mut InlineVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl<T: InlineItem + serde::Serialize, const N: usize> serde::Serialize for InlineVec<T, N> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.as_slice())
    }
}

impl<'de, T: InlineItem + serde::Deserialize<'de>, const N: usize> serde::Deserialize<'de>
    for InlineVec<T, N>
{
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SeqVisitor<T, const N: usize>(PhantomData<T>);

        impl<'de, T: InlineItem + serde::Deserialize<'de>, const N: usize> serde::de::Visitor<'de>
            for SeqVisitor<T, N>
        {
            type Value = InlineVec<T, N>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = InlineVec::new();
                while let Some(item) = seq.next_element()? {
                    out.push(item);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_seq(SeqVisitor(PhantomData))
    }
}
