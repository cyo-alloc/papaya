use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use std::fmt::{self, Formatter};
use std::hash::{BuildHasher, Hash};
use std::marker::PhantomData;

use crate::alloc::Allocator;
use crate::{Guard, HashMap, HashMapRef, HashSet, HashSetRef};

struct MapVisitor<K, V, S, A>
where
    A: Allocator + Clone,
{
    _marker: PhantomData<HashMap<K, V, S, A>>,
}

impl<K, V, S, A, G> Serialize for HashMapRef<'_, K, V, S, A, G>
where
    K: Serialize + Hash + Eq,
    V: Serialize,
    G: Guard,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn serialize<Sr>(&self, serializer: Sr) -> Result<Sr::Ok, Sr::Error>
    where
        Sr: Serializer,
    {
        serializer.collect_map(self)
    }
}

impl<K, V, S, A> Serialize for HashMap<K, V, S, A>
where
    K: Serialize + Hash + Eq,
    V: Serialize,
    S: BuildHasher,
    A: Allocator + Clone + Send + Sync + 'static,
{
    fn serialize<Sr>(&self, serializer: Sr) -> Result<Sr::Ok, Sr::Error>
    where
        Sr: Serializer,
    {
        self.pin()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de, K, V, S, A> Deserialize<'de> for HashMap<K, V, S, A>
where
    K: Deserialize<'de> + Hash + Eq,
    V: Deserialize<'de>,
    S: Default + BuildHasher,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(MapVisitor::new())
    }
}

impl<K, V, S, A> MapVisitor<K, V, S, A>
where
    A: Allocator + Clone,
{
    pub(crate) fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

impl<'de, K, V, S, A> Visitor<'de> for MapVisitor<K, V, S, A>
where
    K: Deserialize<'de> + Hash + Eq,
    V: Deserialize<'de>,
    S: Default + BuildHasher,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    type Value = HashMap<K, V, S, A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "a map")
    }

    fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        let values = match access.size_hint() {
            Some(size) => HashMap::with_capacity_and_hasher_in(size, S::default(), A::default()),
            None => HashMap::with_hasher_in(S::default(), A::default()),
        }
        .map_err(serde::de::Error::custom)?;

        {
            let values = values.pin().map_err(serde::de::Error::custom)?;
            while let Some((key, value)) = access.next_entry()? {
                values
                    .insert(key, value)
                    .map_err(serde::de::Error::custom)?;
            }
        }

        Ok(values)
    }
}

struct SetVisitor<K, S, A>
where
    A: Allocator + Clone,
{
    _marker: PhantomData<HashSet<K, S, A>>,
}

impl<K, S, A, G> Serialize for HashSetRef<'_, K, S, A, G>
where
    K: Serialize + Hash + Eq,
    G: Guard,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn serialize<Sr>(&self, serializer: Sr) -> Result<Sr::Ok, Sr::Error>
    where
        Sr: Serializer,
    {
        serializer.collect_seq(self)
    }
}

impl<K, S, A> Serialize for HashSet<K, S, A>
where
    K: Serialize + Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone + Send + Sync + 'static,
{
    fn serialize<Sr>(&self, serializer: Sr) -> Result<Sr::Ok, Sr::Error>
    where
        Sr: Serializer,
    {
        self.pin()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de, K, S, A> Deserialize<'de> for HashSet<K, S, A>
where
    K: Deserialize<'de> + Hash + Eq,
    S: Default + BuildHasher,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_seq(SetVisitor::new())
    }
}

impl<K, S, A> SetVisitor<K, S, A>
where
    A: Allocator + Clone,
{
    pub(crate) fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

impl<'de, K, S, A> Visitor<'de> for SetVisitor<K, S, A>
where
    K: Deserialize<'de> + Hash + Eq,
    S: Default + BuildHasher,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    type Value = HashSet<K, S, A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "a set")
    }

    fn visit_seq<M>(self, mut access: M) -> Result<Self::Value, M::Error>
    where
        M: SeqAccess<'de>,
    {
        let values = match access.size_hint() {
            Some(size) => HashSet::with_capacity_and_hasher_in(size, S::default(), A::default()),
            None => HashSet::with_hasher_in(S::default(), A::default()),
        }
        .map_err(serde::de::Error::custom)?;

        {
            let values = values.pin().map_err(serde::de::Error::custom)?;
            while let Some(key) = access.next_element()? {
                values.insert(key).map_err(serde::de::Error::custom)?;
            }
        }

        Ok(values)
    }
}

#[cfg(test)]
mod test {
    use crate::HashMap;
    use crate::HashSet;

    #[test]
    fn test_map() {
        let map: HashMap<u8, u8> = HashMap::new().unwrap();
        let guard = map.guard().unwrap();

        map.insert(0, 4, &guard).unwrap();
        map.insert(1, 3, &guard).unwrap();
        map.insert(2, 2, &guard).unwrap();
        map.insert(3, 1, &guard).unwrap();
        map.insert(4, 0, &guard).unwrap();

        let serialized = serde_json::to_string(&map).unwrap();
        let deserialized = serde_json::from_str(&serialized).unwrap();

        assert_eq!(map, deserialized);
    }

    #[test]
    fn test_set() {
        let map: HashSet<u8> = HashSet::new().unwrap();
        let guard = map.guard().unwrap();

        map.insert(0, &guard).unwrap();
        map.insert(1, &guard).unwrap();
        map.insert(2, &guard).unwrap();
        map.insert(3, &guard).unwrap();
        map.insert(4, &guard).unwrap();

        let serialized = serde_json::to_string(&map).unwrap();
        let deserialized = serde_json::from_str(&serialized).unwrap();

        assert_eq!(map, deserialized);
    }
}
