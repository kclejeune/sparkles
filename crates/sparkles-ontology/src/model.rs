//! The OWL 2 structural specification as Rust values: entities, property and class
//! expressions, data ranges, axioms, annotations and the ontology header.
//!
//! Abstract classes of the specification are enums and n-ary operands are sets (or sorted
//! [`Multiset`]s for disjointness and inequality axioms, where repeated operands constrain
//! the repeated member rather than collapsing), so two values are equal exactly when the
//! specification calls them structurally equivalent and every value has a stable order for
//! output.

use crate::vocab;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt;
use std::hash::{Hash, Hasher};

/// A canonical, order-independent multiset of operands.
///
/// Elements are kept in sorted order so structural equality, ordering, hashing and
/// serialized output do not depend on input order, while repeated occurrences are
/// preserved. Disjointness and inequality axioms use this instead of `BTreeSet` because
/// repeating an operand (such as `DisjointClasses(:A :A)` or `DisjointUnion(:C :A :A)`)
/// carries logical meaning that deduplication would lose.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Multiset<T>(Vec<T>);

impl<T> Multiset<T> {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }

    #[doc(hidden)]
    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }

    pub fn as_slice(&self) -> &[T] {
        &self.0
    }

    #[doc(hidden)]
    pub fn from_sorted_vec(values: Vec<T>) -> Self {
        Self(values)
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<T: Ord> Multiset<T> {
    pub fn insert(&mut self, value: T) {
        let pos = match self.0.binary_search(&value) {
            Ok(i) | Err(i) => i,
        };
        self.0.insert(pos, value);
    }

    pub fn contains(&self, value: &T) -> bool {
        self.0.binary_search(value).is_ok()
    }

    pub fn count(&self, value: &T) -> usize {
        let start = self.0.partition_point(|x| x < value);
        let end = self.0.partition_point(|x| x <= value);
        end - start
    }
}

impl<T: Eq> Multiset<T> {
    pub fn has_duplicates(&self) -> bool {
        self.0.windows(2).any(|w| w[0] == w[1])
    }
}

impl<T: Ord> From<Vec<T>> for Multiset<T> {
    fn from(mut values: Vec<T>) -> Self {
        values.sort();
        Self(values)
    }
}

impl<T: Ord, const N: usize> From<[T; N]> for Multiset<T> {
    fn from(values: [T; N]) -> Self {
        Self::from(Vec::from(values))
    }
}

impl<T> From<BTreeSet<T>> for Multiset<T> {
    fn from(values: BTreeSet<T>) -> Self {
        Self(values.into_iter().collect())
    }
}

impl<T: Ord> FromIterator<T> for Multiset<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self::from(iter.into_iter().collect::<Vec<_>>())
    }
}

impl<T: Ord> Extend<T> for Multiset<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let mut incoming: Vec<T> = iter.into_iter().collect();
        if incoming.is_empty() {
            return;
        }
        if self.0.is_empty() {
            incoming.sort();
            self.0 = incoming;
        } else {
            let mut v = std::mem::take(&mut self.0);
            v.append(&mut incoming);
            v.sort();
            self.0 = v;
        }
    }
}

impl<T> IntoIterator for Multiset<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a, T> IntoIterator for &'a Multiset<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<T> AsRef<[T]> for Multiset<T> {
    fn as_ref(&self) -> &[T] {
        &self.0
    }
}

/// An IRI.
pub type Iri = oxrdf::NamedNode;

/// An error for a value that the model cannot hold, such as an invalid IRI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelError(pub String);

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModelError {}

/// An IRI from a string the caller vouches for. [`parse_iri`] checks the syntax.
pub fn iri(s: impl Into<String>) -> Iri {
    oxrdf::NamedNode::new_unchecked(s)
}

/// An IRI, checked for syntax.
pub fn parse_iri(s: &str) -> Result<Iri, ModelError> {
    oxrdf::NamedNode::new(s).map_err(|e| ModelError(format!("invalid IRI <{s}>: {e}")))
}

/// Internal hook allowing `sparkles-owl`'s polled set-insertion comparator to intercept
/// `Ord::cmp` during `BTreeSet::insert` without creating a circular dependency from
/// `sparkles-ontology` to `sparkles-owl`.
#[doc(hidden)]
pub mod set_insert_hook {
    use super::{
        ClassExpression, DataProperty, DataRange, FacetRestriction, Individual, Literal,
        ObjectPropertyExpression,
    };
    use std::cell::Cell;
    use std::cmp::Ordering;

    pub struct Vtable {
        pub cmp_ce: fn(*const (), &ClassExpression, &ClassExpression) -> Ordering,
        pub cmp_dr: fn(*const (), &DataRange, &DataRange) -> Ordering,
        pub cmp_dp: fn(*const (), &DataProperty, &DataProperty) -> Ordering,
        pub cmp_facet: fn(*const (), &FacetRestriction, &FacetRestriction) -> Ordering,
        pub cmp_ind: fn(*const (), &Individual, &Individual) -> Ordering,
        pub cmp_lit: fn(*const (), &Literal, &Literal) -> Ordering,
        pub cmp_ope:
            fn(*const (), &ObjectPropertyExpression, &ObjectPropertyExpression) -> Ordering,
    }

    pub struct Entry {
        pub ctx: *const (),
        pub vtable: &'static Vtable,
    }

    thread_local! {
        static ACTIVE: Cell<*const Entry> = const { Cell::new(std::ptr::null()) };
    }

    struct Restore(*const Entry);

    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.set(self.0);
        }
    }

    /// Run `f` with `entry` installed as the active comparator hook on the current thread,
    /// restoring the previous hook on return or unwind.
    ///
    /// # Safety
    /// `entry.ctx` must remain valid for any callback in `entry.vtable` invoked during `f`
    /// on the current thread.
    pub unsafe fn with_entry<R>(entry: &Entry, f: impl FnOnce() -> R) -> R {
        let _restore = Restore(ACTIVE.replace(std::ptr::from_ref(entry)));
        f()
    }

    /// Suspend any active comparator hook on the current thread for the duration of `f`,
    /// restoring the previous hook on return or unwind.
    pub fn suspend<R>(f: impl FnOnce() -> R) -> R {
        let _restore = Restore(ACTIVE.replace(std::ptr::null()));
        f()
    }

    #[inline]
    pub fn is_active() -> bool {
        !ACTIVE.get().is_null()
    }

    pub trait HookedKey: Sized {
        fn dispatch(entry: &Entry, a: &Self, b: &Self) -> Ordering;
    }

    macro_rules! impl_hooked_key {
        ($($ty:ty => $field:ident),+ $(,)?) => {
            $(impl HookedKey for $ty {
                #[inline]
                fn dispatch(entry: &Entry, a: &Self, b: &Self) -> Ordering {
                    (entry.vtable.$field)(entry.ctx, a, b)
                }
            })+
        };
    }

    impl_hooked_key! {
        ClassExpression => cmp_ce,
        DataRange => cmp_dr,
        DataProperty => cmp_dp,
        FacetRestriction => cmp_facet,
        Individual => cmp_ind,
        Literal => cmp_lit,
        ObjectPropertyExpression => cmp_ope,
    }

    #[inline]
    pub(super) fn compare<T: HookedKey>(a: &T, b: &T) -> Option<Ordering> {
        let ptr = ACTIVE.get();
        if ptr.is_null() {
            return None;
        }
        // SAFETY: non-null pointers are installed only via `with_entry` for the
        // duration of an active lexical stack frame on this thread.
        let entry = unsafe { &*ptr };
        Some(T::dispatch(entry, a, b))
    }
}

// The normal order uses the same field order as the derived implementations.
macro_rules! impl_copy_order {
    ($name:ty, $a:ident, $b:ident, $plain:expr) => {
        impl PartialOrd for $name {
            #[inline]
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        impl Ord for $name {
            #[inline]
            fn cmp(&self, other: &Self) -> Ordering {
                if let Some(order) = set_insert_hook::compare(self, other) {
                    return order;
                }
                let ($a, $b) = (self, other);
                $plain
            }
        }
    };
}

macro_rules! enum_with_copy_order {
    (
        $(#[$meta:meta])* pub enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident($($field:ident : $ty:ty),+)),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant($($ty),+)),+
        }

        impl_copy_order!($name, a, b, {
            #[derive(PartialEq, Eq, PartialOrd, Ord)]
            enum Variant {
                $($variant),+
            }
            fn variant(value: &$name) -> Variant {
                match value {
                    $($name::$variant(..) => Variant::$variant),+
                }
            }
            let order = variant(a).cmp(&variant(b));
            if order.is_ne() {
                return order;
            }
            match a {
                $($name::$variant($($field),+) => {
                    let left = ($($field,)+);
                    let $name::$variant($($field),+) = b else {
                        unreachable!("variant was checked above");
                    };
                    left.cmp(&($($field,)+))
                }),+
            }
        });
    };
}

macro_rules! entity {
    ($(#[$m:meta])* $name:ident) => {
        entity!(@entity $(#[$m])* #[derive(PartialOrd, Ord)] $name);
    };
    (@entity $(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub struct $name(pub Iri);

        impl $name {
            /// The entity with this IRI, which the caller vouches for. `parse` checks it.
            pub fn new(iri: impl Into<String>) -> $name {
                $name(iri_unchecked(iri.into()))
            }

            /// The entity with this IRI, checked for syntax.
            pub fn parse(iri: &str) -> Result<$name, ModelError> {
                parse_iri(iri).map($name)
            }

            pub fn iri(&self) -> &Iri {
                &self.0
            }

            pub fn as_str(&self) -> &str {
                self.0.as_str()
            }
        }

        impl From<Iri> for $name {
            fn from(i: Iri) -> $name {
                $name(i)
            }
        }
    };
}

fn iri_unchecked(s: String) -> Iri {
    oxrdf::NamedNode::new_unchecked(s)
}

entity!(
    /// A class (structural specification §5.1).
    Class
);
entity!(
    /// A datatype (§5.2).
    Datatype
);
entity!(
    /// An object property (§5.3).
    ObjectProperty
);
entity!(
    @entity
    /// A data property (§5.4).
    DataProperty
);
impl_copy_order!(DataProperty, a, b, a.0.cmp(&b.0));
entity!(
    /// An annotation property (§5.5).
    AnnotationProperty
);
entity!(
    /// A named individual (§5.6.1).
    NamedIndividual
);

impl Class {
    pub fn thing() -> Class {
        Class::new(vocab::OWL_THING)
    }
    pub fn nothing() -> Class {
        Class::new(vocab::OWL_NOTHING)
    }
}

impl Datatype {
    pub fn literal() -> Datatype {
        Datatype::new(vocab::RDFS_LITERAL)
    }
}

impl ObjectProperty {
    pub fn top() -> ObjectProperty {
        ObjectProperty::new(vocab::OWL_TOP_OBJECT_PROPERTY)
    }
    pub fn bottom() -> ObjectProperty {
        ObjectProperty::new(vocab::OWL_BOTTOM_OBJECT_PROPERTY)
    }
}

impl DataProperty {
    pub fn top() -> DataProperty {
        DataProperty::new(vocab::OWL_TOP_DATA_PROPERTY)
    }
    pub fn bottom() -> DataProperty {
        DataProperty::new(vocab::OWL_BOTTOM_DATA_PROPERTY)
    }
}

/// An anonymous individual (§5.6.2): a blank node label local to the ontology read.
/// Read from a store, the label is the store's own label for the node, so a later
/// write can name the same node.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnonymousIndividual(pub String);

impl AnonymousIndividual {
    pub fn new(label: impl Into<String>) -> AnonymousIndividual {
        AnonymousIndividual(label.into())
    }
    pub fn label(&self) -> &str {
        &self.0
    }
}

enum_with_copy_order! {
    /// An individual: named or anonymous.
    pub enum Individual {
        Named(individual: NamedIndividual),
        Anonymous(individual: AnonymousIndividual),
    }
}

impl Individual {
    pub fn named(iri: impl Into<String>) -> Individual {
        Individual::Named(NamedIndividual::new(iri))
    }
    pub fn anonymous(label: impl Into<String>) -> Individual {
        Individual::Anonymous(AnonymousIndividual::new(label))
    }
}

/// A literal (§5.7). OWL 2 compares literals by lexical form and datatype, which is
/// what `oxrdf::Literal`'s equality does; this wrapper adds the order the model's sets
/// need.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Literal(pub oxrdf::Literal);

impl Literal {
    pub fn simple(value: impl Into<String>) -> Literal {
        Literal(oxrdf::Literal::new_simple_literal(value))
    }
    pub fn typed(value: impl Into<String>, datatype: &str) -> Literal {
        Literal(oxrdf::Literal::new_typed_literal(value, iri(datatype)))
    }
    pub fn lang(value: impl Into<String>, lang: &str) -> Result<Literal, ModelError> {
        oxrdf::Literal::new_language_tagged_literal(value, lang)
            .map(Literal)
            .map_err(|e| ModelError(format!("invalid language tag '{lang}': {e}")))
    }
    pub fn value(&self) -> &str {
        self.0.value()
    }
    pub fn datatype(&self) -> &str {
        self.0.datatype().as_str()
    }
    pub fn language(&self) -> Option<&str> {
        self.0.language()
    }
    pub fn as_rdf(&self) -> &oxrdf::Literal {
        &self.0
    }
}

impl_copy_order!(
    Literal,
    a,
    b,
    (a.value(), a.datatype(), a.language()).cmp(&(b.value(), b.datatype(), b.language()))
);

impl From<oxrdf::Literal> for Literal {
    fn from(l: oxrdf::Literal) -> Literal {
        Literal(l)
    }
}

/// An entity with its kind, as a declaration names it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Entity {
    Class(Class),
    Datatype(Datatype),
    ObjectProperty(ObjectProperty),
    DataProperty(DataProperty),
    AnnotationProperty(AnnotationProperty),
    NamedIndividual(NamedIndividual),
}

impl Entity {
    pub fn iri(&self) -> &Iri {
        match self {
            Entity::Class(e) => &e.0,
            Entity::Datatype(e) => &e.0,
            Entity::ObjectProperty(e) => &e.0,
            Entity::DataProperty(e) => &e.0,
            Entity::AnnotationProperty(e) => &e.0,
            Entity::NamedIndividual(e) => &e.0,
        }
    }

    pub fn kind(&self) -> EntityKind {
        match self {
            Entity::Class(_) => EntityKind::Class,
            Entity::Datatype(_) => EntityKind::Datatype,
            Entity::ObjectProperty(_) => EntityKind::ObjectProperty,
            Entity::DataProperty(_) => EntityKind::DataProperty,
            Entity::AnnotationProperty(_) => EntityKind::AnnotationProperty,
            Entity::NamedIndividual(_) => EntityKind::NamedIndividual,
        }
    }

    pub fn of_kind(kind: EntityKind, iri: Iri) -> Entity {
        match kind {
            EntityKind::Class => Entity::Class(Class(iri)),
            EntityKind::Datatype => Entity::Datatype(Datatype(iri)),
            EntityKind::ObjectProperty => Entity::ObjectProperty(ObjectProperty(iri)),
            EntityKind::DataProperty => Entity::DataProperty(DataProperty(iri)),
            EntityKind::AnnotationProperty => Entity::AnnotationProperty(AnnotationProperty(iri)),
            EntityKind::NamedIndividual => Entity::NamedIndividual(NamedIndividual(iri)),
        }
    }

    /// Whether the structural specification declares this entity implicitly (§5.8,
    /// Table 5).
    pub fn is_builtin(&self) -> bool {
        let i = self.iri().as_str();
        match self {
            Entity::Class(_) => i == vocab::OWL_THING || i == vocab::OWL_NOTHING,
            Entity::Datatype(_) => vocab::is_builtin_datatype(i),
            Entity::ObjectProperty(_) => {
                i == vocab::OWL_TOP_OBJECT_PROPERTY || i == vocab::OWL_BOTTOM_OBJECT_PROPERTY
            }
            Entity::DataProperty(_) => {
                i == vocab::OWL_TOP_DATA_PROPERTY || i == vocab::OWL_BOTTOM_DATA_PROPERTY
            }
            Entity::AnnotationProperty(_) => vocab::is_builtin_annotation_property(i),
            Entity::NamedIndividual(_) => false,
        }
    }
}

/// The six kinds of entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntityKind {
    Class,
    Datatype,
    ObjectProperty,
    DataProperty,
    AnnotationProperty,
    NamedIndividual,
}

impl EntityKind {
    pub const ALL: [EntityKind; 6] = [
        EntityKind::Class,
        EntityKind::Datatype,
        EntityKind::ObjectProperty,
        EntityKind::DataProperty,
        EntityKind::AnnotationProperty,
        EntityKind::NamedIndividual,
    ];

    /// The functional-style name: `Class`, `Datatype`, `ObjectProperty`, …
    pub fn name(self) -> &'static str {
        match self {
            EntityKind::Class => "Class",
            EntityKind::Datatype => "Datatype",
            EntityKind::ObjectProperty => "ObjectProperty",
            EntityKind::DataProperty => "DataProperty",
            EntityKind::AnnotationProperty => "AnnotationProperty",
            EntityKind::NamedIndividual => "NamedIndividual",
        }
    }

    pub fn parse(s: &str) -> Option<EntityKind> {
        EntityKind::ALL.into_iter().find(|k| k.name() == s)
    }

    /// The type of the declaration's triple in RDF.
    pub fn rdf_type(self) -> &'static str {
        match self {
            EntityKind::Class => vocab::OWL_CLASS,
            EntityKind::Datatype => vocab::RDFS_DATATYPE,
            EntityKind::ObjectProperty => vocab::OWL_OBJECT_PROPERTY,
            EntityKind::DataProperty => vocab::OWL_DATATYPE_PROPERTY,
            EntityKind::AnnotationProperty => vocab::OWL_ANNOTATION_PROPERTY,
            EntityKind::NamedIndividual => vocab::OWL_NAMED_INDIVIDUAL,
        }
    }

    pub fn of_rdf_type(t: &str) -> Option<EntityKind> {
        EntityKind::ALL.into_iter().find(|k| k.rdf_type() == t)
    }
}

enum_with_copy_order! {
    /// An object property expression (§6.1): a property or its inverse.
    pub enum ObjectPropertyExpression {
        Property(property: ObjectProperty),
        InverseOf(property: ObjectProperty),
    }
}

impl ObjectPropertyExpression {
    /// The named property the expression is built on.
    pub fn named(&self) -> &ObjectProperty {
        match self {
            ObjectPropertyExpression::Property(p) | ObjectPropertyExpression::InverseOf(p) => p,
        }
    }

    /// INV of the structural specification's §11.1.
    pub fn inverse(&self) -> ObjectPropertyExpression {
        match self {
            ObjectPropertyExpression::Property(p) => ObjectPropertyExpression::InverseOf(p.clone()),
            ObjectPropertyExpression::InverseOf(p) => ObjectPropertyExpression::Property(p.clone()),
        }
    }
}

impl From<ObjectProperty> for ObjectPropertyExpression {
    fn from(p: ObjectProperty) -> ObjectPropertyExpression {
        ObjectPropertyExpression::Property(p)
    }
}

impl From<&ObjectProperty> for ObjectPropertyExpression {
    fn from(p: &ObjectProperty) -> ObjectPropertyExpression {
        ObjectPropertyExpression::Property(p.clone())
    }
}

impl From<&ObjectPropertyExpression> for ObjectPropertyExpression {
    fn from(p: &ObjectPropertyExpression) -> ObjectPropertyExpression {
        p.clone()
    }
}

/// A facet restriction of a datatype restriction.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FacetRestriction {
    pub facet: Iri,
    pub value: Literal,
}

impl_copy_order!(
    FacetRestriction,
    a,
    b,
    (&a.facet, &a.value).cmp(&(&b.facet, &b.value))
);

enum_with_copy_order! {
    /// A data range (§7).
    pub enum DataRange {
        Datatype(datatype: Datatype),
        IntersectionOf(ranges: BTreeSet<DataRange>),
        UnionOf(ranges: BTreeSet<DataRange>),
        ComplementOf(range: Box<DataRange>),
        OneOf(literals: BTreeSet<Literal>),
        DatatypeRestriction(datatype: Datatype, facets: BTreeSet<FacetRestriction>),
    }
}

impl From<Datatype> for DataRange {
    fn from(d: Datatype) -> DataRange {
        DataRange::Datatype(d)
    }
}

enum_with_copy_order! {
    /// A class expression (§8).
    pub enum ClassExpression {
        Class(class: Class),
        ObjectIntersectionOf(classes: BTreeSet<ClassExpression>),
        ObjectUnionOf(classes: BTreeSet<ClassExpression>),
        ObjectComplementOf(class: Box<ClassExpression>),
        ObjectOneOf(individuals: BTreeSet<Individual>),
        ObjectSomeValuesFrom(property: ObjectPropertyExpression, filler: Box<ClassExpression>),
        ObjectAllValuesFrom(property: ObjectPropertyExpression, filler: Box<ClassExpression>),
        ObjectHasValue(property: ObjectPropertyExpression, value: Individual),
        ObjectHasSelf(property: ObjectPropertyExpression),
        ObjectMinCardinality(count: u32, property: ObjectPropertyExpression, filler: Option<Box<ClassExpression>>),
        ObjectMaxCardinality(count: u32, property: ObjectPropertyExpression, filler: Option<Box<ClassExpression>>),
        ObjectExactCardinality(count: u32, property: ObjectPropertyExpression, filler: Option<Box<ClassExpression>>),
        /// The data properties are a list: their number is the data range's arity.
        DataSomeValuesFrom(properties: Vec<DataProperty>, range: DataRange),
        DataAllValuesFrom(properties: Vec<DataProperty>, range: DataRange),
        DataHasValue(property: DataProperty, value: Literal),
        DataMinCardinality(count: u32, property: DataProperty, range: Option<DataRange>),
        DataMaxCardinality(count: u32, property: DataProperty, range: Option<DataRange>),
        DataExactCardinality(count: u32, property: DataProperty, range: Option<DataRange>),
    }
}

impl ClassExpression {
    /// `ObjectSomeValuesFrom(p c)`.
    pub fn some(p: impl Into<ObjectPropertyExpression>, c: impl Into<ClassExpression>) -> Self {
        ClassExpression::ObjectSomeValuesFrom(p.into(), Box::new(c.into()))
    }
    /// `ObjectAllValuesFrom(p c)`.
    pub fn all(p: impl Into<ObjectPropertyExpression>, c: impl Into<ClassExpression>) -> Self {
        ClassExpression::ObjectAllValuesFrom(p.into(), Box::new(c.into()))
    }
    /// `ObjectIntersectionOf(…)`.
    pub fn and(cs: impl IntoIterator<Item = ClassExpression>) -> Self {
        ClassExpression::ObjectIntersectionOf(cs.into_iter().collect())
    }
    /// `ObjectUnionOf(…)`.
    pub fn or(cs: impl IntoIterator<Item = ClassExpression>) -> Self {
        ClassExpression::ObjectUnionOf(cs.into_iter().collect())
    }
    /// `ObjectComplementOf(c)`.
    pub fn not(c: impl Into<ClassExpression>) -> Self {
        ClassExpression::ObjectComplementOf(Box::new(c.into()))
    }

    /// The class, when the expression is a class.
    pub fn as_class(&self) -> Option<&Class> {
        match self {
            ClassExpression::Class(c) => Some(c),
            _ => None,
        }
    }

    /// The functional-style name of the expression's type.
    pub fn type_name(&self) -> &'static str {
        match self {
            ClassExpression::Class(_) => "Class",
            ClassExpression::ObjectIntersectionOf(_) => "ObjectIntersectionOf",
            ClassExpression::ObjectUnionOf(_) => "ObjectUnionOf",
            ClassExpression::ObjectComplementOf(_) => "ObjectComplementOf",
            ClassExpression::ObjectOneOf(_) => "ObjectOneOf",
            ClassExpression::ObjectSomeValuesFrom(..) => "ObjectSomeValuesFrom",
            ClassExpression::ObjectAllValuesFrom(..) => "ObjectAllValuesFrom",
            ClassExpression::ObjectHasValue(..) => "ObjectHasValue",
            ClassExpression::ObjectHasSelf(_) => "ObjectHasSelf",
            ClassExpression::ObjectMinCardinality(..) => "ObjectMinCardinality",
            ClassExpression::ObjectMaxCardinality(..) => "ObjectMaxCardinality",
            ClassExpression::ObjectExactCardinality(..) => "ObjectExactCardinality",
            ClassExpression::DataSomeValuesFrom(..) => "DataSomeValuesFrom",
            ClassExpression::DataAllValuesFrom(..) => "DataAllValuesFrom",
            ClassExpression::DataHasValue(..) => "DataHasValue",
            ClassExpression::DataMinCardinality(..) => "DataMinCardinality",
            ClassExpression::DataMaxCardinality(..) => "DataMaxCardinality",
            ClassExpression::DataExactCardinality(..) => "DataExactCardinality",
        }
    }
}

impl From<Class> for ClassExpression {
    fn from(c: Class) -> ClassExpression {
        ClassExpression::Class(c)
    }
}

impl From<&Class> for ClassExpression {
    fn from(c: &Class) -> ClassExpression {
        ClassExpression::Class(c.clone())
    }
}

impl From<&ClassExpression> for ClassExpression {
    fn from(c: &ClassExpression) -> ClassExpression {
        c.clone()
    }
}

/// The subproperty side of `SubObjectPropertyOf`: an expression or a chain.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SubObjectPropertyExpression {
    Expression(ObjectPropertyExpression),
    Chain(Vec<ObjectPropertyExpression>),
}

/// The subject of an annotation assertion: an IRI or an anonymous individual.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnnotationSubject {
    Iri(Iri),
    Anonymous(AnonymousIndividual),
}

/// The value of an annotation: an IRI, a literal or an anonymous individual.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnnotationValue {
    Iri(Iri),
    Literal(Literal),
    Anonymous(AnonymousIndividual),
}

/// An annotation (§10.1), which may itself be annotated.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Annotation {
    pub property: AnnotationProperty,
    pub value: AnnotationValue,
    pub annotations: BTreeSet<Annotation>,
}

impl Annotation {
    pub fn new(property: AnnotationProperty, value: AnnotationValue) -> Annotation {
        Annotation {
            property,
            value,
            annotations: BTreeSet::new(),
        }
    }

    /// `rdfs:comment` with a plain string.
    pub fn comment(text: &str) -> Annotation {
        Annotation::new(
            AnnotationProperty::new(vocab::RDFS_COMMENT),
            AnnotationValue::Literal(Literal::simple(text)),
        )
    }

    /// `rdfs:label` with a plain string.
    pub fn label(text: &str) -> Annotation {
        Annotation::new(
            AnnotationProperty::new(vocab::RDFS_LABEL),
            AnnotationValue::Literal(Literal::simple(text)),
        )
    }

    /// Structural equality matching [`PartialEq`], polling `check` at each annotation node
    /// so large or deeply nested annotation trees stop cooperatively on cancellation.
    pub fn try_eq<E>(
        &self,
        other: &Self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        check()?;
        if self.property != other.property || self.value != other.value {
            return Ok(false);
        }
        Self::try_set_eq(&self.annotations, &other.annotations, check)
    }

    /// Structural hash compatible with [`Self::try_eq`], polling `check` at each node.
    pub fn try_hash<H: Hasher, E>(
        &self,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        self.property.hash(state);
        self.value.hash(state);
        Self::try_set_hash(&self.annotations, state, check)
    }

    /// Cooperatively cancellable equality for canonical annotation sets.
    pub fn try_set_eq<E>(
        a: &BTreeSet<Annotation>,
        b: &BTreeSet<Annotation>,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        check()?;
        if a.len() != b.len() {
            return Ok(false);
        }
        for (x, y) in a.iter().zip(b.iter()) {
            if !x.try_eq(y, check)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Cooperatively cancellable hash for canonical annotation sets.
    pub fn try_set_hash<H: Hasher, E>(
        set: &BTreeSet<Annotation>,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        set.len().hash(state);
        for a in set {
            a.try_hash(state, check)?;
        }
        Ok(())
    }
}

/// A SWRL variable (`Variable(iri)` in functional syntax, `swrl:Variable` in RDF).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SwrlVariable(pub Iri);

impl SwrlVariable {
    /// The variable with this IRI, which the caller vouches for. [`Self::parse`] checks it.
    pub fn new(iri: impl Into<String>) -> Self {
        Self(iri_unchecked(iri.into()))
    }

    /// The variable with this IRI, checked for syntax.
    pub fn parse(iri: &str) -> Result<Self, ModelError> {
        parse_iri(iri).map(Self)
    }

    pub fn iri(&self) -> &Iri {
        &self.0
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl From<Iri> for SwrlVariable {
    fn from(i: Iri) -> Self {
        Self(i)
    }
}

/// An individual argument of a SWRL atom: a variable or an individual.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SwrlIArg {
    Variable(SwrlVariable),
    Individual(Individual),
}

impl From<SwrlVariable> for SwrlIArg {
    fn from(v: SwrlVariable) -> Self {
        Self::Variable(v)
    }
}

impl From<Individual> for SwrlIArg {
    fn from(i: Individual) -> Self {
        Self::Individual(i)
    }
}

impl From<NamedIndividual> for SwrlIArg {
    fn from(i: NamedIndividual) -> Self {
        Self::Individual(Individual::Named(i))
    }
}

/// A data argument of a SWRL atom: a variable or a literal.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SwrlDArg {
    Variable(SwrlVariable),
    Literal(Literal),
}

impl From<SwrlVariable> for SwrlDArg {
    fn from(v: SwrlVariable) -> Self {
        Self::Variable(v)
    }
}

impl From<Literal> for SwrlDArg {
    fn from(l: Literal) -> Self {
        Self::Literal(l)
    }
}

/// An atom in the body or head of a SWRL `DLSafeRule`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SwrlAtom {
    ClassAtom(ClassExpression, SwrlIArg),
    DataRangeAtom(DataRange, SwrlDArg),
    ObjectPropertyAtom(ObjectPropertyExpression, SwrlIArg, SwrlIArg),
    DataPropertyAtom(DataProperty, SwrlIArg, SwrlDArg),
    BuiltInAtom(Iri, Vec<SwrlDArg>),
    SameIndividualAtom(SwrlIArg, SwrlIArg),
    DifferentIndividualsAtom(SwrlIArg, SwrlIArg),
}

/// A SWRL `DLSafeRule` axiom (`DLSafeRule(Body(...) Head(...))`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DlSafeRule {
    pub body: Vec<SwrlAtom>,
    pub head: Vec<SwrlAtom>,
}

/// Alias matching the OWL 2 Functional-Style Syntax keyword `DLSafeRule`.
pub type DLSafeRule = DlSafeRule;

impl DlSafeRule {
    pub fn new(body: Vec<SwrlAtom>, head: Vec<SwrlAtom>) -> Self {
        Self { body, head }
    }

    /// Whether the rule satisfies DL-safety and SWRL range-restriction:
    /// every head individual variable is bound by a non-built-in body atom, every head
    /// data variable and every built-in body variable is bound by a non-built-in body data
    /// atom or as the output argument (`args[0]`) of a functional `swrlb:*` built-in whose
    /// inputs (`args[1..]`) are bound, no built-in appears in the head, no anonymous
    /// individual occurs in the rule, and no variable is typed as both an individual
    /// variable and a data/built-in variable.
    pub fn is_dl_safe(&self) -> bool {
        let mut body_ind_vars: BTreeSet<&str> = BTreeSet::new();
        let mut body_data_vars: BTreeSet<&str> = BTreeSet::new();
        let mut ind_vars: BTreeSet<&str> = BTreeSet::new();
        let mut data_vars: BTreeSet<&str> = BTreeSet::new();
        let mut body_builtins: Vec<(&str, &[SwrlDArg])> = Vec::new();

        fn is_binding_swrlb(iri: &str, arity: usize) -> bool {
            let Some(local) = iri.strip_prefix(crate::vocab::SWRLB) else {
                return false;
            };
            match local {
                "unaryPlus" | "unaryMinus" | "abs" | "ceiling" | "floor" | "round"
                | "stringLength" | "upperCase" | "lowerCase" | "normalizeSpace" | "booleanNot" => {
                    arity == 2
                }
                "subtract" | "divide" | "integerDivide" | "mod" => arity == 3,
                "add" | "multiply" => arity >= 3,
                "stringConcat" => arity >= 2,
                "substring" => arity == 3 || arity == 4,
                _ => false,
            }
        }

        fn check_iarg<'a>(
            arg: &'a SwrlIArg,
            in_body: bool,
            body_ind_vars: &mut BTreeSet<&'a str>,
            ind_vars: &mut BTreeSet<&'a str>,
        ) -> bool {
            match arg {
                SwrlIArg::Variable(v) => {
                    ind_vars.insert(v.as_str());
                    if in_body {
                        body_ind_vars.insert(v.as_str());
                        true
                    } else {
                        body_ind_vars.contains(v.as_str())
                    }
                }
                SwrlIArg::Individual(Individual::Named(_)) => true,
                SwrlIArg::Individual(Individual::Anonymous(_)) => false,
            }
        }

        fn check_darg<'a>(
            arg: &'a SwrlDArg,
            in_body: bool,
            body_data_vars: &mut BTreeSet<&'a str>,
            data_vars: &mut BTreeSet<&'a str>,
        ) -> bool {
            if let SwrlDArg::Variable(v) = arg {
                data_vars.insert(v.as_str());
                if in_body {
                    body_data_vars.insert(v.as_str());
                    true
                } else {
                    body_data_vars.contains(v.as_str())
                }
            } else {
                true
            }
        }

        for atom in &self.body {
            let ok = match atom {
                SwrlAtom::ClassAtom(_, a) => check_iarg(a, true, &mut body_ind_vars, &mut ind_vars),
                SwrlAtom::DataRangeAtom(_, a) => {
                    check_darg(a, true, &mut body_data_vars, &mut data_vars)
                }
                SwrlAtom::ObjectPropertyAtom(_, a, b)
                | SwrlAtom::SameIndividualAtom(a, b)
                | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                    check_iarg(a, true, &mut body_ind_vars, &mut ind_vars)
                        && check_iarg(b, true, &mut body_ind_vars, &mut ind_vars)
                }
                SwrlAtom::DataPropertyAtom(_, a, b) => {
                    check_iarg(a, true, &mut body_ind_vars, &mut ind_vars)
                        && check_darg(b, true, &mut body_data_vars, &mut data_vars)
                }
                SwrlAtom::BuiltInAtom(bi, args) => {
                    for a in args {
                        if let SwrlDArg::Variable(v) = a {
                            data_vars.insert(v.as_str());
                        }
                    }
                    body_builtins.push((bi.as_str(), args.as_slice()));
                    true
                }
            };
            if !ok {
                return false;
            }
        }

        // Propagate variables functionally bound as args[0] of functional swrlb:* built-ins
        // whose input arguments (args[1..]) are all literals or already bound data variables.
        let mut progress = true;
        while progress {
            progress = false;
            for &(bi, args) in &body_builtins {
                if !is_binding_swrlb(bi, args.len()) {
                    continue;
                }
                let inputs_bound = args[1..].iter().all(|a| match a {
                    SwrlDArg::Literal(_) => true,
                    SwrlDArg::Variable(v) => body_data_vars.contains(v.as_str()),
                });
                if inputs_bound
                    && let Some(SwrlDArg::Variable(v0)) = args.first()
                    && body_data_vars.insert(v0.as_str())
                {
                    progress = true;
                }
            }
        }

        // Reject any built-in-only variable that was never bound by a non-built-in data atom
        // or a functional swrlb:* output binding.
        for &(_, args) in &body_builtins {
            for a in args {
                if let SwrlDArg::Variable(v) = a
                    && !body_data_vars.contains(v.as_str())
                {
                    return false;
                }
            }
        }

        for atom in &self.head {
            let ok = match atom {
                SwrlAtom::ClassAtom(_, a) => {
                    check_iarg(a, false, &mut body_ind_vars, &mut ind_vars)
                }
                SwrlAtom::DataRangeAtom(_, a) => {
                    check_darg(a, false, &mut body_data_vars, &mut data_vars)
                }
                SwrlAtom::ObjectPropertyAtom(_, a, b)
                | SwrlAtom::SameIndividualAtom(a, b)
                | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                    check_iarg(a, false, &mut body_ind_vars, &mut ind_vars)
                        && check_iarg(b, false, &mut body_ind_vars, &mut ind_vars)
                }
                SwrlAtom::DataPropertyAtom(_, a, b) => {
                    check_iarg(a, false, &mut body_ind_vars, &mut ind_vars)
                        && check_darg(b, false, &mut body_data_vars, &mut data_vars)
                }
                SwrlAtom::BuiltInAtom(..) => false,
            };
            if !ok {
                return false;
            }
        }
        ind_vars.is_disjoint(&data_vars)
    }
}

/// The kind and operands of an axiom (§9), without its annotations.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AxiomKind {
    Declaration(Entity),

    SubClassOf(ClassExpression, ClassExpression),
    EquivalentClasses(BTreeSet<ClassExpression>),
    DisjointClasses(Multiset<ClassExpression>),
    DisjointUnion(Class, Multiset<ClassExpression>),

    SubObjectPropertyOf(SubObjectPropertyExpression, ObjectPropertyExpression),
    EquivalentObjectProperties(BTreeSet<ObjectPropertyExpression>),
    DisjointObjectProperties(Multiset<ObjectPropertyExpression>),
    InverseObjectProperties(ObjectPropertyExpression, ObjectPropertyExpression),
    ObjectPropertyDomain(ObjectPropertyExpression, ClassExpression),
    ObjectPropertyRange(ObjectPropertyExpression, ClassExpression),
    FunctionalObjectProperty(ObjectPropertyExpression),
    InverseFunctionalObjectProperty(ObjectPropertyExpression),
    ReflexiveObjectProperty(ObjectPropertyExpression),
    IrreflexiveObjectProperty(ObjectPropertyExpression),
    SymmetricObjectProperty(ObjectPropertyExpression),
    AsymmetricObjectProperty(ObjectPropertyExpression),
    TransitiveObjectProperty(ObjectPropertyExpression),

    SubDataPropertyOf(DataProperty, DataProperty),
    EquivalentDataProperties(BTreeSet<DataProperty>),
    DisjointDataProperties(Multiset<DataProperty>),
    DataPropertyDomain(DataProperty, ClassExpression),
    DataPropertyRange(DataProperty, DataRange),
    FunctionalDataProperty(DataProperty),

    DatatypeDefinition(Datatype, DataRange),
    HasKey(
        ClassExpression,
        BTreeSet<ObjectPropertyExpression>,
        BTreeSet<DataProperty>,
    ),

    SameIndividual(BTreeSet<Individual>),
    DifferentIndividuals(Multiset<Individual>),
    ClassAssertion(ClassExpression, Individual),
    ObjectPropertyAssertion(ObjectPropertyExpression, Individual, Individual),
    NegativeObjectPropertyAssertion(ObjectPropertyExpression, Individual, Individual),
    DataPropertyAssertion(DataProperty, Individual, Literal),
    NegativeDataPropertyAssertion(DataProperty, Individual, Literal),

    AnnotationAssertion(AnnotationProperty, AnnotationSubject, AnnotationValue),
    SubAnnotationPropertyOf(AnnotationProperty, AnnotationProperty),
    AnnotationPropertyDomain(AnnotationProperty, Iri),
    AnnotationPropertyRange(AnnotationProperty, Iri),

    DlSafeRule(DlSafeRule),
}

/// The type of an axiom, as its functional-style name gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AxiomType {
    Declaration,
    SubClassOf,
    EquivalentClasses,
    DisjointClasses,
    DisjointUnion,
    SubObjectPropertyOf,
    EquivalentObjectProperties,
    DisjointObjectProperties,
    InverseObjectProperties,
    ObjectPropertyDomain,
    ObjectPropertyRange,
    FunctionalObjectProperty,
    InverseFunctionalObjectProperty,
    ReflexiveObjectProperty,
    IrreflexiveObjectProperty,
    SymmetricObjectProperty,
    AsymmetricObjectProperty,
    TransitiveObjectProperty,
    SubDataPropertyOf,
    EquivalentDataProperties,
    DisjointDataProperties,
    DataPropertyDomain,
    DataPropertyRange,
    FunctionalDataProperty,
    DatatypeDefinition,
    HasKey,
    SameIndividual,
    DifferentIndividuals,
    ClassAssertion,
    ObjectPropertyAssertion,
    NegativeObjectPropertyAssertion,
    DataPropertyAssertion,
    NegativeDataPropertyAssertion,
    AnnotationAssertion,
    SubAnnotationPropertyOf,
    AnnotationPropertyDomain,
    AnnotationPropertyRange,
    DlSafeRule,
}

impl AxiomType {
    pub const ALL: [AxiomType; 38] = [
        AxiomType::Declaration,
        AxiomType::SubClassOf,
        AxiomType::EquivalentClasses,
        AxiomType::DisjointClasses,
        AxiomType::DisjointUnion,
        AxiomType::SubObjectPropertyOf,
        AxiomType::EquivalentObjectProperties,
        AxiomType::DisjointObjectProperties,
        AxiomType::InverseObjectProperties,
        AxiomType::ObjectPropertyDomain,
        AxiomType::ObjectPropertyRange,
        AxiomType::FunctionalObjectProperty,
        AxiomType::InverseFunctionalObjectProperty,
        AxiomType::ReflexiveObjectProperty,
        AxiomType::IrreflexiveObjectProperty,
        AxiomType::SymmetricObjectProperty,
        AxiomType::AsymmetricObjectProperty,
        AxiomType::TransitiveObjectProperty,
        AxiomType::SubDataPropertyOf,
        AxiomType::EquivalentDataProperties,
        AxiomType::DisjointDataProperties,
        AxiomType::DataPropertyDomain,
        AxiomType::DataPropertyRange,
        AxiomType::FunctionalDataProperty,
        AxiomType::DatatypeDefinition,
        AxiomType::HasKey,
        AxiomType::SameIndividual,
        AxiomType::DifferentIndividuals,
        AxiomType::ClassAssertion,
        AxiomType::ObjectPropertyAssertion,
        AxiomType::NegativeObjectPropertyAssertion,
        AxiomType::DataPropertyAssertion,
        AxiomType::NegativeDataPropertyAssertion,
        AxiomType::AnnotationAssertion,
        AxiomType::SubAnnotationPropertyOf,
        AxiomType::AnnotationPropertyDomain,
        AxiomType::AnnotationPropertyRange,
        AxiomType::DlSafeRule,
    ];

    pub fn name(self) -> &'static str {
        match self {
            AxiomType::Declaration => "Declaration",
            AxiomType::SubClassOf => "SubClassOf",
            AxiomType::EquivalentClasses => "EquivalentClasses",
            AxiomType::DisjointClasses => "DisjointClasses",
            AxiomType::DisjointUnion => "DisjointUnion",
            AxiomType::SubObjectPropertyOf => "SubObjectPropertyOf",
            AxiomType::EquivalentObjectProperties => "EquivalentObjectProperties",
            AxiomType::DisjointObjectProperties => "DisjointObjectProperties",
            AxiomType::InverseObjectProperties => "InverseObjectProperties",
            AxiomType::ObjectPropertyDomain => "ObjectPropertyDomain",
            AxiomType::ObjectPropertyRange => "ObjectPropertyRange",
            AxiomType::FunctionalObjectProperty => "FunctionalObjectProperty",
            AxiomType::InverseFunctionalObjectProperty => "InverseFunctionalObjectProperty",
            AxiomType::ReflexiveObjectProperty => "ReflexiveObjectProperty",
            AxiomType::IrreflexiveObjectProperty => "IrreflexiveObjectProperty",
            AxiomType::SymmetricObjectProperty => "SymmetricObjectProperty",
            AxiomType::AsymmetricObjectProperty => "AsymmetricObjectProperty",
            AxiomType::TransitiveObjectProperty => "TransitiveObjectProperty",
            AxiomType::SubDataPropertyOf => "SubDataPropertyOf",
            AxiomType::EquivalentDataProperties => "EquivalentDataProperties",
            AxiomType::DisjointDataProperties => "DisjointDataProperties",
            AxiomType::DataPropertyDomain => "DataPropertyDomain",
            AxiomType::DataPropertyRange => "DataPropertyRange",
            AxiomType::FunctionalDataProperty => "FunctionalDataProperty",
            AxiomType::DatatypeDefinition => "DatatypeDefinition",
            AxiomType::HasKey => "HasKey",
            AxiomType::SameIndividual => "SameIndividual",
            AxiomType::DifferentIndividuals => "DifferentIndividuals",
            AxiomType::ClassAssertion => "ClassAssertion",
            AxiomType::ObjectPropertyAssertion => "ObjectPropertyAssertion",
            AxiomType::NegativeObjectPropertyAssertion => "NegativeObjectPropertyAssertion",
            AxiomType::DataPropertyAssertion => "DataPropertyAssertion",
            AxiomType::NegativeDataPropertyAssertion => "NegativeDataPropertyAssertion",
            AxiomType::AnnotationAssertion => "AnnotationAssertion",
            AxiomType::SubAnnotationPropertyOf => "SubAnnotationPropertyOf",
            AxiomType::AnnotationPropertyDomain => "AnnotationPropertyDomain",
            AxiomType::AnnotationPropertyRange => "AnnotationPropertyRange",
            AxiomType::DlSafeRule => "DLSafeRule",
        }
    }

    pub fn parse(s: &str) -> Option<AxiomType> {
        AxiomType::ALL.into_iter().find(|t| t.name() == s)
    }

    /// Whether axioms of this type are assertions about individuals (§9.6), which a
    /// store ontology reads lazily.
    pub fn is_assertion(self) -> bool {
        matches!(
            self,
            AxiomType::SameIndividual
                | AxiomType::DifferentIndividuals
                | AxiomType::ClassAssertion
                | AxiomType::ObjectPropertyAssertion
                | AxiomType::NegativeObjectPropertyAssertion
                | AxiomType::DataPropertyAssertion
                | AxiomType::NegativeDataPropertyAssertion
        )
    }
}

impl AxiomKind {
    pub fn axiom_type(&self) -> AxiomType {
        use AxiomKind as K;
        match self {
            K::Declaration(_) => AxiomType::Declaration,
            K::SubClassOf(..) => AxiomType::SubClassOf,
            K::EquivalentClasses(_) => AxiomType::EquivalentClasses,
            K::DisjointClasses(_) => AxiomType::DisjointClasses,
            K::DisjointUnion(..) => AxiomType::DisjointUnion,
            K::SubObjectPropertyOf(..) => AxiomType::SubObjectPropertyOf,
            K::EquivalentObjectProperties(_) => AxiomType::EquivalentObjectProperties,
            K::DisjointObjectProperties(_) => AxiomType::DisjointObjectProperties,
            K::InverseObjectProperties(..) => AxiomType::InverseObjectProperties,
            K::ObjectPropertyDomain(..) => AxiomType::ObjectPropertyDomain,
            K::ObjectPropertyRange(..) => AxiomType::ObjectPropertyRange,
            K::FunctionalObjectProperty(_) => AxiomType::FunctionalObjectProperty,
            K::InverseFunctionalObjectProperty(_) => AxiomType::InverseFunctionalObjectProperty,
            K::ReflexiveObjectProperty(_) => AxiomType::ReflexiveObjectProperty,
            K::IrreflexiveObjectProperty(_) => AxiomType::IrreflexiveObjectProperty,
            K::SymmetricObjectProperty(_) => AxiomType::SymmetricObjectProperty,
            K::AsymmetricObjectProperty(_) => AxiomType::AsymmetricObjectProperty,
            K::TransitiveObjectProperty(_) => AxiomType::TransitiveObjectProperty,
            K::SubDataPropertyOf(..) => AxiomType::SubDataPropertyOf,
            K::EquivalentDataProperties(_) => AxiomType::EquivalentDataProperties,
            K::DisjointDataProperties(_) => AxiomType::DisjointDataProperties,
            K::DataPropertyDomain(..) => AxiomType::DataPropertyDomain,
            K::DataPropertyRange(..) => AxiomType::DataPropertyRange,
            K::FunctionalDataProperty(_) => AxiomType::FunctionalDataProperty,
            K::DatatypeDefinition(..) => AxiomType::DatatypeDefinition,
            K::HasKey(..) => AxiomType::HasKey,
            K::SameIndividual(_) => AxiomType::SameIndividual,
            K::DifferentIndividuals(_) => AxiomType::DifferentIndividuals,
            K::ClassAssertion(..) => AxiomType::ClassAssertion,
            K::ObjectPropertyAssertion(..) => AxiomType::ObjectPropertyAssertion,
            K::NegativeObjectPropertyAssertion(..) => AxiomType::NegativeObjectPropertyAssertion,
            K::DataPropertyAssertion(..) => AxiomType::DataPropertyAssertion,
            K::NegativeDataPropertyAssertion(..) => AxiomType::NegativeDataPropertyAssertion,
            K::AnnotationAssertion(..) => AxiomType::AnnotationAssertion,
            K::SubAnnotationPropertyOf(..) => AxiomType::SubAnnotationPropertyOf,
            K::AnnotationPropertyDomain(..) => AxiomType::AnnotationPropertyDomain,
            K::AnnotationPropertyRange(..) => AxiomType::AnnotationPropertyRange,
            K::DlSafeRule(_) => AxiomType::DlSafeRule,
        }
    }
}

/// An axiom with its annotations. Two axioms are equal when their structure and their
/// annotations are equal (§9).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Axiom {
    pub kind: AxiomKind,
    pub annotations: BTreeSet<Annotation>,
}

impl From<AxiomKind> for Axiom {
    fn from(kind: AxiomKind) -> Axiom {
        Axiom {
            kind,
            annotations: BTreeSet::new(),
        }
    }
}

impl Axiom {
    pub fn new(kind: AxiomKind) -> Axiom {
        kind.into()
    }

    /// The axiom with an annotation added.
    pub fn annotated(mut self, a: Annotation) -> Axiom {
        self.annotations.insert(a);
        self
    }

    pub fn axiom_type(&self) -> AxiomType {
        self.kind.axiom_type()
    }

    /// The axiom without its annotations.
    pub fn without_annotations(&self) -> Axiom {
        Axiom::new(self.kind.clone())
    }

    pub fn declaration(e: Entity) -> Axiom {
        AxiomKind::Declaration(e).into()
    }

    pub fn sub_class_of(sub: impl Into<ClassExpression>, sup: impl Into<ClassExpression>) -> Axiom {
        AxiomKind::SubClassOf(sub.into(), sup.into()).into()
    }

    pub fn equivalent_classes(cs: impl IntoIterator<Item = ClassExpression>) -> Axiom {
        AxiomKind::EquivalentClasses(cs.into_iter().collect()).into()
    }

    pub fn disjoint_classes(cs: impl IntoIterator<Item = ClassExpression>) -> Axiom {
        AxiomKind::DisjointClasses(cs.into_iter().collect()).into()
    }

    pub fn disjoint_union(c: Class, cs: impl IntoIterator<Item = ClassExpression>) -> Axiom {
        AxiomKind::DisjointUnion(c, cs.into_iter().collect()).into()
    }

    pub fn disjoint_object_properties(
        ps: impl IntoIterator<Item = ObjectPropertyExpression>,
    ) -> Axiom {
        AxiomKind::DisjointObjectProperties(ps.into_iter().collect()).into()
    }

    pub fn disjoint_data_properties(ps: impl IntoIterator<Item = DataProperty>) -> Axiom {
        AxiomKind::DisjointDataProperties(ps.into_iter().collect()).into()
    }

    pub fn different_individuals(is: impl IntoIterator<Item = Individual>) -> Axiom {
        AxiomKind::DifferentIndividuals(is.into_iter().collect()).into()
    }

    pub fn class_assertion(c: impl Into<ClassExpression>, i: Individual) -> Axiom {
        AxiomKind::ClassAssertion(c.into(), i).into()
    }

    /// The entities of the axiom's signature, as their positions type them. Built-in
    /// entities are included.
    pub fn signature(&self) -> BTreeSet<Entity> {
        let mut s = Signature::default();
        s.axiom(&self.kind);
        for a in &self.annotations {
            s.annotation(a);
        }
        s.0
    }

    /// The entities of the axiom's signature, as [`Axiom::signature`] gives them, and the
    /// axiom's [`Shape`].
    pub fn signature_and_shape(&self) -> (BTreeSet<Entity>, Shape) {
        let mut s = Signature::default();
        s.axiom(&self.kind);
        for a in &self.annotations {
            s.annotation(a);
        }
        (s.0, s.1)
    }

    /// The IRIs the axiom mentions in any position, annotations and their values
    /// included.
    pub fn mentions(&self, iri: &str) -> bool {
        self.try_mentions::<std::convert::Infallible>(iri, &mut || Ok(()))
            .unwrap_or_else(|e| match e {})
    }

    /// Like [`Axiom::mentions`], walking the axiom without allocating a signature set and
    /// invoking `check` at each visited element so callers can stop a large-axiom scan early.
    pub fn try_mentions<E>(
        &self,
        iri: &str,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        struct MentionFinder<'a, F> {
            iri: &'a str,
            check: F,
        }

        impl<E, F: FnMut() -> Result<(), E>> MentionFinder<'_, F> {
            fn iri(&mut self, s: &str) -> Result<bool, E> {
                (self.check)()?;
                Ok(s == self.iri)
            }

            fn class(&mut self, c: &Class) -> Result<bool, E> {
                self.iri(c.as_str())
            }

            fn ope(&mut self, p: &ObjectPropertyExpression) -> Result<bool, E> {
                self.iri(p.named().as_str())
            }

            fn dp(&mut self, p: &DataProperty) -> Result<bool, E> {
                self.iri(p.as_str())
            }

            fn ind(&mut self, i: &Individual) -> Result<bool, E> {
                (self.check)()?;
                Ok(matches!(i, Individual::Named(n) if n.as_str() == self.iri))
            }

            fn lit(&mut self, l: &Literal) -> Result<bool, E> {
                (self.check)()?;
                Ok(l.language().is_none()
                    && l.datatype() != vocab::XSD_STRING
                    && l.datatype() == self.iri)
            }

            fn ann_value(&mut self, v: &AnnotationValue) -> Result<bool, E> {
                match v {
                    AnnotationValue::Iri(u) => self.iri(u.as_str()),
                    AnnotationValue::Literal(l) => self.lit(l),
                    AnnotationValue::Anonymous(_) => {
                        (self.check)()?;
                        Ok(false)
                    }
                }
            }

            fn annotation(&mut self, a: &Annotation) -> Result<bool, E> {
                if self.iri(a.property.as_str())? || self.ann_value(&a.value)? {
                    return Ok(true);
                }
                for nested in &a.annotations {
                    if self.annotation(nested)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }

            fn ce(&mut self, c: &ClassExpression) -> Result<bool, E> {
                use ClassExpression as C;
                match c {
                    C::Class(c) => self.class(c),
                    C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                        for c in cs {
                            if self.ce(c)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    C::ObjectComplementOf(c) => self.ce(c),
                    C::ObjectOneOf(is) => {
                        for i in is {
                            if self.ind(i)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    C::ObjectSomeValuesFrom(p, c) | C::ObjectAllValuesFrom(p, c) => {
                        Ok(self.ope(p)? || self.ce(c)?)
                    }
                    C::ObjectHasValue(p, i) => Ok(self.ope(p)? || self.ind(i)?),
                    C::ObjectHasSelf(p) => self.ope(p),
                    C::ObjectMinCardinality(_, p, c)
                    | C::ObjectMaxCardinality(_, p, c)
                    | C::ObjectExactCardinality(_, p, c) => {
                        if self.ope(p)? {
                            return Ok(true);
                        }
                        match c {
                            Some(c) => self.ce(c),
                            None => Ok(false),
                        }
                    }
                    C::DataSomeValuesFrom(ps, r) | C::DataAllValuesFrom(ps, r) => {
                        for p in ps {
                            if self.dp(p)? {
                                return Ok(true);
                            }
                        }
                        self.dr(r)
                    }
                    C::DataHasValue(p, l) => Ok(self.dp(p)? || self.lit(l)?),
                    C::DataMinCardinality(_, p, r)
                    | C::DataMaxCardinality(_, p, r)
                    | C::DataExactCardinality(_, p, r) => {
                        if self.dp(p)? {
                            return Ok(true);
                        }
                        match r {
                            Some(r) => self.dr(r),
                            None => Ok(false),
                        }
                    }
                }
            }

            fn dr(&mut self, r: &DataRange) -> Result<bool, E> {
                match r {
                    DataRange::Datatype(d) => self.iri(d.as_str()),
                    DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
                        for r in rs {
                            if self.dr(r)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    DataRange::ComplementOf(r) => self.dr(r),
                    DataRange::OneOf(ls) => {
                        for l in ls {
                            if self.lit(l)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    DataRange::DatatypeRestriction(d, fs) => {
                        if self.iri(d.as_str())? {
                            return Ok(true);
                        }
                        for f in fs {
                            if self.lit(&f.value)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                }
            }

            fn axiom(&mut self, k: &AxiomKind) -> Result<bool, E> {
                use AxiomKind as K;
                match k {
                    K::Declaration(e) => self.iri(e.iri().as_str()),
                    K::SubClassOf(a, b) => Ok(self.ce(a)? || self.ce(b)?),
                    K::EquivalentClasses(cs) => {
                        for c in cs {
                            if self.ce(c)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::DisjointClasses(cs) => {
                        for c in cs {
                            if self.ce(c)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::DisjointUnion(c, cs) => {
                        if self.class(c)? {
                            return Ok(true);
                        }
                        for c in cs {
                            if self.ce(c)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::SubObjectPropertyOf(sub, sup) => {
                        let sub_hit = match sub {
                            SubObjectPropertyExpression::Expression(p) => self.ope(p)?,
                            SubObjectPropertyExpression::Chain(ps) => {
                                let mut hit = false;
                                for p in ps {
                                    if self.ope(p)? {
                                        hit = true;
                                        break;
                                    }
                                }
                                hit
                            }
                        };
                        Ok(sub_hit || self.ope(sup)?)
                    }
                    K::EquivalentObjectProperties(ps) => {
                        for p in ps {
                            if self.ope(p)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::DisjointObjectProperties(ps) => {
                        for p in ps {
                            if self.ope(p)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::InverseObjectProperties(a, b) => Ok(self.ope(a)? || self.ope(b)?),
                    K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                        Ok(self.ope(p)? || self.ce(c)?)
                    }
                    K::FunctionalObjectProperty(p)
                    | K::InverseFunctionalObjectProperty(p)
                    | K::ReflexiveObjectProperty(p)
                    | K::IrreflexiveObjectProperty(p)
                    | K::SymmetricObjectProperty(p)
                    | K::AsymmetricObjectProperty(p)
                    | K::TransitiveObjectProperty(p) => self.ope(p),
                    K::SubDataPropertyOf(a, b) => Ok(self.dp(a)? || self.dp(b)?),
                    K::EquivalentDataProperties(ps) => {
                        for p in ps {
                            if self.dp(p)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::DisjointDataProperties(ps) => {
                        for p in ps {
                            if self.dp(p)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::DataPropertyDomain(p, c) => Ok(self.dp(p)? || self.ce(c)?),
                    K::DataPropertyRange(p, r) => Ok(self.dp(p)? || self.dr(r)?),
                    K::FunctionalDataProperty(p) => self.dp(p),
                    K::DatatypeDefinition(d, r) => Ok(self.iri(d.as_str())? || self.dr(r)?),
                    K::HasKey(c, ops, dps) => {
                        if self.ce(c)? {
                            return Ok(true);
                        }
                        for p in ops {
                            if self.ope(p)? {
                                return Ok(true);
                            }
                        }
                        for p in dps {
                            if self.dp(p)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::SameIndividual(is) => {
                        for i in is {
                            if self.ind(i)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::DifferentIndividuals(is) => {
                        for i in is {
                            if self.ind(i)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    K::ClassAssertion(c, i) => Ok(self.ce(c)? || self.ind(i)?),
                    K::ObjectPropertyAssertion(p, a, b)
                    | K::NegativeObjectPropertyAssertion(p, a, b) => {
                        Ok(self.ope(p)? || self.ind(a)? || self.ind(b)?)
                    }
                    K::DataPropertyAssertion(p, a, l)
                    | K::NegativeDataPropertyAssertion(p, a, l) => {
                        Ok(self.dp(p)? || self.ind(a)? || self.lit(l)?)
                    }
                    K::AnnotationAssertion(p, s, v) => {
                        if self.iri(p.as_str())? {
                            return Ok(true);
                        }
                        if let AnnotationSubject::Iri(s) = s
                            && self.iri(s.as_str())?
                        {
                            return Ok(true);
                        }
                        self.ann_value(v)
                    }
                    K::SubAnnotationPropertyOf(a, b) => {
                        Ok(self.iri(a.as_str())? || self.iri(b.as_str())?)
                    }
                    K::AnnotationPropertyDomain(p, d) | K::AnnotationPropertyRange(p, d) => {
                        Ok(self.iri(p.as_str())? || self.iri(d.as_str())?)
                    }
                    K::DlSafeRule(rule) => {
                        for atom in rule.body.iter().chain(rule.head.iter()) {
                            let hit = match atom {
                                SwrlAtom::ClassAtom(c, a) => self.ce(c)? || self.swrl_iarg(a)?,
                                SwrlAtom::DataRangeAtom(r, a) => {
                                    self.dr(r)? || self.swrl_darg(a)?
                                }
                                SwrlAtom::ObjectPropertyAtom(p, a, b) => {
                                    self.ope(p)? || self.swrl_iarg(a)? || self.swrl_iarg(b)?
                                }
                                SwrlAtom::DataPropertyAtom(p, a, b) => {
                                    self.dp(p)? || self.swrl_iarg(a)? || self.swrl_darg(b)?
                                }
                                SwrlAtom::BuiltInAtom(bi, args) => {
                                    if self.iri(bi.as_str())? {
                                        true
                                    } else {
                                        let mut found = false;
                                        for a in args {
                                            if self.swrl_darg(a)? {
                                                found = true;
                                                break;
                                            }
                                        }
                                        found
                                    }
                                }
                                SwrlAtom::SameIndividualAtom(a, b)
                                | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                                    self.swrl_iarg(a)? || self.swrl_iarg(b)?
                                }
                            };
                            if hit {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                }
            }

            fn swrl_iarg(&mut self, a: &SwrlIArg) -> Result<bool, E> {
                match a {
                    SwrlIArg::Variable(v) => self.iri(v.as_str()),
                    SwrlIArg::Individual(i) => self.ind(i),
                }
            }

            fn swrl_darg(&mut self, a: &SwrlDArg) -> Result<bool, E> {
                match a {
                    SwrlDArg::Variable(v) => self.iri(v.as_str()),
                    SwrlDArg::Literal(l) => self.lit(l),
                }
            }
        }

        let mut finder = MentionFinder { iri, check };
        if finder.axiom(&self.kind)? {
            return Ok(true);
        }
        for a in &self.annotations {
            if finder.annotation(a)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Structural equality matching [`PartialEq`], polling `check` across the axiom core
    /// and its annotation set so large axioms stop cooperatively on cancellation.
    pub fn try_eq<E>(
        &self,
        other: &Self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        if !self.kind.try_eq(&other.kind, check)? {
            return Ok(false);
        }
        Annotation::try_set_eq(&self.annotations, &other.annotations, check)
    }

    /// Structural hash compatible with [`Self::try_eq`], polling `check` across the axiom
    /// core and its annotation set.
    pub fn try_hash<H: Hasher, E>(
        &self,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        self.kind.try_hash(state, check)?;
        Annotation::try_set_hash(&self.annotations, state, check)
    }

    /// The axioms the reverse mapping reads from this axiom's triples: an equivalence
    /// or `SameIndividual` of more than two operands is written as pairwise triples and
    /// read as one binary axiom per pair, and an object property assertion of an inverse
    /// property is written and read as the assertion of the named property with the
    /// individuals swapped. Every other axiom is its own normal form.
    pub fn normal_forms(&self) -> Vec<Axiom> {
        fn pairs<T: Clone + Ord>(
            set: &BTreeSet<T>,
            annotations: &BTreeSet<Annotation>,
            f: impl Fn(BTreeSet<T>) -> AxiomKind,
        ) -> Vec<Axiom> {
            let items: Vec<&T> = set.iter().collect();
            items
                .windows(2)
                .map(|w| Axiom {
                    kind: f([w[0].clone(), w[1].clone()].into_iter().collect()),
                    annotations: annotations.clone(),
                })
                .collect()
        }
        let a = &self.annotations;
        match &self.kind {
            AxiomKind::EquivalentClasses(s) if s.len() > 2 => {
                pairs(s, a, AxiomKind::EquivalentClasses)
            }
            AxiomKind::EquivalentObjectProperties(s) if s.len() > 2 => {
                pairs(s, a, AxiomKind::EquivalentObjectProperties)
            }
            AxiomKind::EquivalentDataProperties(s) if s.len() > 2 => {
                pairs(s, a, AxiomKind::EquivalentDataProperties)
            }
            AxiomKind::SameIndividual(s) if s.len() > 2 => pairs(s, a, AxiomKind::SameIndividual),
            AxiomKind::ObjectPropertyAssertion(ObjectPropertyExpression::InverseOf(p), x, y) => {
                vec![Axiom {
                    kind: AxiomKind::ObjectPropertyAssertion(
                        ObjectPropertyExpression::Property(p.clone()),
                        y.clone(),
                        x.clone(),
                    ),
                    annotations: a.clone(),
                }]
            }
            _ => vec![self.clone()],
        }
    }

    /// Visit each normal form of this axiom without cloning `self` in the common case,
    /// stopping early if `f` returns `Ok(false)` or `Err(_)`.
    pub fn for_each_normal_form<E>(
        &self,
        mut f: impl FnMut(std::borrow::Cow<'_, Axiom>) -> Result<bool, E>,
    ) -> Result<bool, E> {
        fn visit_pairs<T: Clone + Ord, E>(
            set: &BTreeSet<T>,
            annotations: &BTreeSet<Annotation>,
            make: impl Fn(BTreeSet<T>) -> AxiomKind,
            f: &mut impl FnMut(std::borrow::Cow<'_, Axiom>) -> Result<bool, E>,
        ) -> Result<bool, E> {
            let mut it = set.iter();
            let Some(mut prev) = it.next() else {
                return Ok(true);
            };
            for next in it {
                let ax = Axiom {
                    kind: make([prev.clone(), next.clone()].into_iter().collect()),
                    annotations: annotations.clone(),
                };
                if !f(std::borrow::Cow::Owned(ax))? {
                    return Ok(false);
                }
                prev = next;
            }
            Ok(true)
        }
        let a = &self.annotations;
        match &self.kind {
            AxiomKind::EquivalentClasses(s) if s.len() > 2 => {
                visit_pairs(s, a, AxiomKind::EquivalentClasses, &mut f)
            }
            AxiomKind::EquivalentObjectProperties(s) if s.len() > 2 => {
                visit_pairs(s, a, AxiomKind::EquivalentObjectProperties, &mut f)
            }
            AxiomKind::EquivalentDataProperties(s) if s.len() > 2 => {
                visit_pairs(s, a, AxiomKind::EquivalentDataProperties, &mut f)
            }
            AxiomKind::SameIndividual(s) if s.len() > 2 => {
                visit_pairs(s, a, AxiomKind::SameIndividual, &mut f)
            }
            AxiomKind::ObjectPropertyAssertion(ObjectPropertyExpression::InverseOf(p), x, y) => {
                f(std::borrow::Cow::Owned(Axiom {
                    kind: AxiomKind::ObjectPropertyAssertion(
                        ObjectPropertyExpression::Property(p.clone()),
                        y.clone(),
                        x.clone(),
                    ),
                    annotations: a.clone(),
                }))
            }
            _ => f(std::borrow::Cow::Borrowed(self)),
        }
    }
}

/// The signature of a structure, collected by walking it, its [`Shape`], and whether
/// the walk met an `ObjectHasSelf`, which the classifier's incremental runs read.
#[derive(Default)]
#[doc(hidden)]
pub struct Signature(pub BTreeSet<Entity>, pub Shape, pub bool);

/// What a walk of a structure found besides its signature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// an `ObjectInverseOf` anywhere
    pub inverses: bool,
    /// a facet of a datatype restriction that is not one of the OWL 2 facets
    pub other_facets: bool,
    /// the deepest nesting of class expressions and data ranges, 1 for a class
    pub depth: usize,
    /// the deepest nesting of annotations, 1 for an annotation without annotations
    pub annotation_depth: usize,
    /// the nesting at the point of the walk
    at: usize,
}

impl Shape {
    fn enter(&mut self) {
        self.at += 1;
        self.depth = self.depth.max(self.at);
    }
}

impl Signature {
    /// Whether an axiom names an individual in any position but its annotations.
    #[doc(hidden)]
    pub fn names_individual(k: &AxiomKind) -> bool {
        let mut s = Signature::default();
        s.axiom(k);
        s.0.iter().any(|e| matches!(e, Entity::NamedIndividual(_)))
    }

    fn class(&mut self, c: &Class) {
        self.0.insert(Entity::Class(c.clone()));
    }
    fn ope(&mut self, p: &ObjectPropertyExpression) {
        self.1.inverses |= matches!(p, ObjectPropertyExpression::InverseOf(_));
        self.0.insert(Entity::ObjectProperty(p.named().clone()));
    }
    fn dp(&mut self, p: &DataProperty) {
        self.0.insert(Entity::DataProperty(p.clone()));
    }
    fn ind(&mut self, i: &Individual) {
        if let Individual::Named(n) = i {
            self.0.insert(Entity::NamedIndividual(n.clone()));
        }
    }
    fn lit(&mut self, l: &Literal) {
        // a literal's datatype is part of the signature (§5.8.1 types it)
        if l.language().is_none() && l.datatype() != vocab::XSD_STRING {
            self.0.insert(Entity::Datatype(Datatype::new(l.datatype())));
        }
    }

    #[doc(hidden)]
    pub fn ce(&mut self, c: &ClassExpression) {
        self.1.enter();
        self.ce_inner(c);
        self.1.at -= 1;
    }

    fn ce_inner(&mut self, c: &ClassExpression) {
        use ClassExpression as C;
        match c {
            C::Class(c) => self.class(c),
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                cs.iter().for_each(|c| self.ce(c))
            }
            C::ObjectComplementOf(c) => self.ce(c),
            C::ObjectOneOf(is) => is.iter().for_each(|i| self.ind(i)),
            C::ObjectSomeValuesFrom(p, c) | C::ObjectAllValuesFrom(p, c) => {
                self.ope(p);
                self.ce(c);
            }
            C::ObjectHasValue(p, i) => {
                self.ope(p);
                self.ind(i);
            }
            C::ObjectHasSelf(p) => {
                self.2 = true;
                self.ope(p);
            }
            C::ObjectMinCardinality(_, p, c)
            | C::ObjectMaxCardinality(_, p, c)
            | C::ObjectExactCardinality(_, p, c) => {
                self.ope(p);
                if let Some(c) = c {
                    self.ce(c);
                }
            }
            C::DataSomeValuesFrom(ps, r) | C::DataAllValuesFrom(ps, r) => {
                ps.iter().for_each(|p| self.dp(p));
                self.dr(r);
            }
            C::DataHasValue(p, l) => {
                self.dp(p);
                self.lit(l);
            }
            C::DataMinCardinality(_, p, r)
            | C::DataMaxCardinality(_, p, r)
            | C::DataExactCardinality(_, p, r) => {
                self.dp(p);
                if let Some(r) = r {
                    self.dr(r);
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn dr(&mut self, r: &DataRange) {
        self.1.enter();
        self.dr_inner(r);
        self.1.at -= 1;
    }

    fn dr_inner(&mut self, r: &DataRange) {
        match r {
            DataRange::Datatype(d) => {
                self.0.insert(Entity::Datatype(d.clone()));
            }
            DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
                rs.iter().for_each(|r| self.dr(r))
            }
            DataRange::ComplementOf(r) => self.dr(r),
            DataRange::OneOf(ls) => ls.iter().for_each(|l| self.lit(l)),
            DataRange::DatatypeRestriction(d, fs) => {
                self.0.insert(Entity::Datatype(d.clone()));
                for f in fs {
                    self.1.other_facets |= !crate::vocab::FACETS.contains(&f.facet.as_str());
                    self.lit(&f.value);
                }
            }
        }
    }

    fn annotation(&mut self, a: &Annotation) {
        self.annotation_at(a, 1);
    }

    fn annotation_at(&mut self, a: &Annotation, depth: usize) {
        self.1.annotation_depth = self.1.annotation_depth.max(depth);
        self.0
            .insert(Entity::AnnotationProperty(a.property.clone()));
        if let AnnotationValue::Literal(l) = &a.value {
            self.lit(l);
        }
        for a in &a.annotations {
            self.annotation_at(a, depth + 1);
        }
    }

    #[doc(hidden)]
    pub fn axiom(&mut self, k: &AxiomKind) {
        use AxiomKind as K;
        match k {
            K::Declaration(e) => {
                self.0.insert(e.clone());
            }
            K::SubClassOf(a, b) => {
                self.ce(a);
                self.ce(b);
            }
            K::EquivalentClasses(cs) => cs.iter().for_each(|c| self.ce(c)),
            K::DisjointClasses(cs) => cs.iter().for_each(|c| self.ce(c)),
            K::DisjointUnion(c, cs) => {
                self.class(c);
                cs.iter().for_each(|c| self.ce(c));
            }
            K::SubObjectPropertyOf(sub, sup) => {
                match sub {
                    SubObjectPropertyExpression::Expression(p) => self.ope(p),
                    SubObjectPropertyExpression::Chain(ps) => ps.iter().for_each(|p| self.ope(p)),
                }
                self.ope(sup);
            }
            K::EquivalentObjectProperties(ps) => ps.iter().for_each(|p| self.ope(p)),
            K::DisjointObjectProperties(ps) => ps.iter().for_each(|p| self.ope(p)),
            K::InverseObjectProperties(a, b) => {
                self.ope(a);
                self.ope(b);
            }
            K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                self.ope(p);
                self.ce(c);
            }
            K::FunctionalObjectProperty(p)
            | K::InverseFunctionalObjectProperty(p)
            | K::ReflexiveObjectProperty(p)
            | K::IrreflexiveObjectProperty(p)
            | K::SymmetricObjectProperty(p)
            | K::AsymmetricObjectProperty(p)
            | K::TransitiveObjectProperty(p) => self.ope(p),
            K::SubDataPropertyOf(a, b) => {
                self.dp(a);
                self.dp(b);
            }
            K::EquivalentDataProperties(ps) => ps.iter().for_each(|p| self.dp(p)),
            K::DisjointDataProperties(ps) => ps.iter().for_each(|p| self.dp(p)),
            K::DataPropertyDomain(p, c) => {
                self.dp(p);
                self.ce(c);
            }
            K::DataPropertyRange(p, r) => {
                self.dp(p);
                self.dr(r);
            }
            K::FunctionalDataProperty(p) => self.dp(p),
            K::DatatypeDefinition(d, r) => {
                self.0.insert(Entity::Datatype(d.clone()));
                self.dr(r);
            }
            K::HasKey(c, ops, dps) => {
                self.ce(c);
                ops.iter().for_each(|p| self.ope(p));
                dps.iter().for_each(|p| self.dp(p));
            }
            K::SameIndividual(is) => is.iter().for_each(|i| self.ind(i)),
            K::DifferentIndividuals(is) => is.iter().for_each(|i| self.ind(i)),
            K::ClassAssertion(c, i) => {
                self.ce(c);
                self.ind(i);
            }
            K::ObjectPropertyAssertion(p, a, b) | K::NegativeObjectPropertyAssertion(p, a, b) => {
                self.ope(p);
                self.ind(a);
                self.ind(b);
            }
            K::DataPropertyAssertion(p, a, l) | K::NegativeDataPropertyAssertion(p, a, l) => {
                self.dp(p);
                self.ind(a);
                self.lit(l);
            }
            K::AnnotationAssertion(p, _, v) => {
                self.0.insert(Entity::AnnotationProperty(p.clone()));
                if let AnnotationValue::Literal(l) = v {
                    self.lit(l);
                }
            }
            K::SubAnnotationPropertyOf(a, b) => {
                self.0.insert(Entity::AnnotationProperty(a.clone()));
                self.0.insert(Entity::AnnotationProperty(b.clone()));
            }
            K::AnnotationPropertyDomain(p, _) | K::AnnotationPropertyRange(p, _) => {
                self.0.insert(Entity::AnnotationProperty(p.clone()));
            }
            K::DlSafeRule(rule) => {
                for atom in rule.body.iter().chain(rule.head.iter()) {
                    match atom {
                        SwrlAtom::ClassAtom(c, a) => {
                            self.ce(c);
                            if let SwrlIArg::Individual(i) = a {
                                self.ind(i);
                            }
                        }
                        SwrlAtom::DataRangeAtom(r, a) => {
                            self.dr(r);
                            if let SwrlDArg::Literal(l) = a {
                                self.lit(l);
                            }
                        }
                        SwrlAtom::ObjectPropertyAtom(p, a, b) => {
                            self.ope(p);
                            if let SwrlIArg::Individual(i) = a {
                                self.ind(i);
                            }
                            if let SwrlIArg::Individual(i) = b {
                                self.ind(i);
                            }
                        }
                        SwrlAtom::DataPropertyAtom(p, a, b) => {
                            self.dp(p);
                            if let SwrlIArg::Individual(i) = a {
                                self.ind(i);
                            }
                            if let SwrlDArg::Literal(l) = b {
                                self.lit(l);
                            }
                        }
                        SwrlAtom::BuiltInAtom(_, args) => {
                            for a in args {
                                if let SwrlDArg::Literal(l) = a {
                                    self.lit(l);
                                }
                            }
                        }
                        SwrlAtom::SameIndividualAtom(a, b)
                        | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                            if let SwrlIArg::Individual(i) = a {
                                self.ind(i);
                            }
                            if let SwrlIArg::Individual(i) = b {
                                self.ind(i);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Zero-allocation visitor invoking `on_class` for every `Class` and `on_ind` for every
    /// `NamedIndividual` mentioned anywhere in `k` (excluding annotations).
    #[doc(hidden)]
    pub fn visit_classes_and_individuals<'a>(
        k: &'a AxiomKind,
        on_class: &mut impl FnMut(&'a Class),
        on_ind: &mut impl FnMut(&'a NamedIndividual),
    ) {
        Self::try_visit_classes_and_individuals::<std::convert::Infallible>(
            k,
            &mut |c| {
                on_class(c);
                Ok(())
            },
            &mut |i| {
                on_ind(i);
                Ok(())
            },
        )
        .unwrap_or_else(|e| match e {})
    }

    /// Like [`Signature::visit_classes_and_individuals`], with callbacks that can fail:
    /// the walk returns at the first error, also inside a wide n-ary axiom.
    #[doc(hidden)]
    pub fn try_visit_classes_and_individuals<'a, E>(
        k: &'a AxiomKind,
        on_class: &mut impl FnMut(&'a Class) -> Result<(), E>,
        on_ind: &mut impl FnMut(&'a NamedIndividual) -> Result<(), E>,
    ) -> Result<(), E> {
        fn visit_ind<'a, E>(
            i: &'a Individual,
            on_ind: &mut impl FnMut(&'a NamedIndividual) -> Result<(), E>,
        ) -> Result<(), E> {
            if let Individual::Named(n) = i {
                on_ind(n)?;
            }
            Ok(())
        }
        fn visit_ce<'a, E>(
            c: &'a ClassExpression,
            on_class: &mut impl FnMut(&'a Class) -> Result<(), E>,
            on_ind: &mut impl FnMut(&'a NamedIndividual) -> Result<(), E>,
        ) -> Result<(), E> {
            use ClassExpression as C;
            match c {
                C::Class(c) => on_class(c)?,
                C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                    for x in cs {
                        visit_ce(x, on_class, on_ind)?;
                    }
                }
                C::ObjectComplementOf(c)
                | C::ObjectSomeValuesFrom(_, c)
                | C::ObjectAllValuesFrom(_, c) => visit_ce(c, on_class, on_ind)?,
                C::ObjectOneOf(is) => {
                    for i in is {
                        visit_ind(i, on_ind)?;
                    }
                }
                C::ObjectHasValue(_, i) => visit_ind(i, on_ind)?,
                C::ObjectMinCardinality(_, _, Some(c))
                | C::ObjectMaxCardinality(_, _, Some(c))
                | C::ObjectExactCardinality(_, _, Some(c)) => visit_ce(c, on_class, on_ind)?,
                C::ObjectHasSelf(_)
                | C::ObjectMinCardinality(_, _, None)
                | C::ObjectMaxCardinality(_, _, None)
                | C::ObjectExactCardinality(_, _, None)
                | C::DataSomeValuesFrom(_, _)
                | C::DataAllValuesFrom(_, _)
                | C::DataHasValue(_, _)
                | C::DataMinCardinality(_, _, _)
                | C::DataMaxCardinality(_, _, _)
                | C::DataExactCardinality(_, _, _) => {}
            }
            Ok(())
        }
        use AxiomKind as K;
        match k {
            K::Declaration(Entity::Class(c)) => on_class(c)?,
            K::Declaration(Entity::NamedIndividual(n)) => on_ind(n)?,
            K::SubClassOf(a, b) => {
                visit_ce(a, on_class, on_ind)?;
                visit_ce(b, on_class, on_ind)?;
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    visit_ce(c, on_class, on_ind)?;
                }
            }
            K::DisjointClasses(cs) => {
                for c in cs {
                    visit_ce(c, on_class, on_ind)?;
                }
            }
            K::DisjointUnion(c, cs) => {
                on_class(c)?;
                for x in cs {
                    visit_ce(x, on_class, on_ind)?;
                }
            }
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::HasKey(c, _, _) => visit_ce(c, on_class, on_ind)?,
            K::SameIndividual(is) => {
                for i in is {
                    visit_ind(i, on_ind)?;
                }
            }
            K::DifferentIndividuals(is) => {
                for i in is {
                    visit_ind(i, on_ind)?;
                }
            }
            K::ClassAssertion(c, i) => {
                visit_ce(c, on_class, on_ind)?;
                visit_ind(i, on_ind)?;
            }
            K::ObjectPropertyAssertion(_, a, b) | K::NegativeObjectPropertyAssertion(_, a, b) => {
                visit_ind(a, on_ind)?;
                visit_ind(b, on_ind)?;
            }
            K::DataPropertyAssertion(_, a, _) | K::NegativeDataPropertyAssertion(_, a, _) => {
                visit_ind(a, on_ind)?;
            }
            K::Declaration(_)
            | K::SubObjectPropertyOf(_, _)
            | K::EquivalentObjectProperties(_)
            | K::DisjointObjectProperties(_)
            | K::InverseObjectProperties(_, _)
            | K::FunctionalObjectProperty(_)
            | K::InverseFunctionalObjectProperty(_)
            | K::ReflexiveObjectProperty(_)
            | K::IrreflexiveObjectProperty(_)
            | K::SymmetricObjectProperty(_)
            | K::AsymmetricObjectProperty(_)
            | K::TransitiveObjectProperty(_)
            | K::SubDataPropertyOf(_, _)
            | K::EquivalentDataProperties(_)
            | K::DisjointDataProperties(_)
            | K::DataPropertyRange(_, _)
            | K::FunctionalDataProperty(_)
            | K::DatatypeDefinition(_, _)
            | K::AnnotationAssertion(_, _, _)
            | K::SubAnnotationPropertyOf(_, _)
            | K::AnnotationPropertyDomain(_, _)
            | K::AnnotationPropertyRange(_, _) => {}
            K::DlSafeRule(rule) => {
                for atom in rule.body.iter().chain(rule.head.iter()) {
                    match atom {
                        SwrlAtom::ClassAtom(c, a) => {
                            visit_ce(c, on_class, on_ind)?;
                            if let SwrlIArg::Individual(i) = a {
                                visit_ind(i, on_ind)?;
                            }
                        }
                        SwrlAtom::ObjectPropertyAtom(_, a, b)
                        | SwrlAtom::SameIndividualAtom(a, b)
                        | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                            if let SwrlIArg::Individual(i) = a {
                                visit_ind(i, on_ind)?;
                            }
                            if let SwrlIArg::Individual(i) = b {
                                visit_ind(i, on_ind)?;
                            }
                        }
                        SwrlAtom::DataPropertyAtom(_, a, _) => {
                            if let SwrlIArg::Individual(i) = a {
                                visit_ind(i, on_ind)?;
                            }
                        }
                        SwrlAtom::DataRangeAtom(..) | SwrlAtom::BuiltInAtom(..) => {}
                    }
                }
            }
        }
        Ok(())
    }
}

/// Borrowed entity or leaf visited during an allocation-free walk of an axiom's
/// structure. Matches [`Signature::axiom`] entity classification while also visiting
/// anonymous individuals and simple literals so callers can poll cooperatively inside
/// wide n-ary axioms.
#[doc(hidden)]
pub enum EntityRef<'a> {
    Class(&'a Class),
    Datatype(&'a str),
    ObjectProperty(&'a ObjectProperty),
    DataProperty(&'a DataProperty),
    AnnotationProperty(&'a AnnotationProperty),
    NamedIndividual(&'a NamedIndividual),
    AnonymousIndividual,
    OtherLeaf,
    /// an `ObjectHasSelf` restriction, reported before its property
    SelfRestriction,
}

impl EntityRef<'_> {
    #[inline]
    #[doc(hidden)]
    pub fn iri_str(&self) -> Option<&str> {
        match self {
            EntityRef::Class(e) => Some(e.as_str()),
            EntityRef::Datatype(s) => Some(s),
            EntityRef::ObjectProperty(e) => Some(e.as_str()),
            EntityRef::DataProperty(e) => Some(e.as_str()),
            EntityRef::AnnotationProperty(e) => Some(e.as_str()),
            EntityRef::NamedIndividual(e) => Some(e.as_str()),
            EntityRef::AnonymousIndividual | EntityRef::OtherLeaf | EntityRef::SelfRestriction => {
                None
            }
        }
    }
}

fn visit_entity<'a, E>(
    e: &'a Entity,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    match e {
        Entity::Class(c) => f(EntityRef::Class(c)),
        Entity::Datatype(d) => f(EntityRef::Datatype(d.as_str())),
        Entity::ObjectProperty(p) => f(EntityRef::ObjectProperty(p)),
        Entity::DataProperty(p) => f(EntityRef::DataProperty(p)),
        Entity::AnnotationProperty(p) => f(EntityRef::AnnotationProperty(p)),
        Entity::NamedIndividual(i) => f(EntityRef::NamedIndividual(i)),
    }
}

fn visit_ind<'a, E>(
    i: &'a Individual,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    match i {
        Individual::Named(n) => f(EntityRef::NamedIndividual(n)),
        Individual::Anonymous(_) => f(EntityRef::AnonymousIndividual),
    }
}

fn visit_lit<'a, E>(
    l: &'a Literal,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    if l.language().is_none() && l.datatype() != vocab::XSD_STRING {
        f(EntityRef::Datatype(l.datatype()))
    } else {
        f(EntityRef::OtherLeaf)
    }
}

fn visit_dr<'a, const STEPS: bool, E>(
    r: &'a DataRange,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    if STEPS {
        f(EntityRef::OtherLeaf)?;
    }
    match r {
        DataRange::Datatype(d) => f(EntityRef::Datatype(d.as_str())),
        DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
            for r in rs {
                visit_dr::<STEPS, _>(r, f)?;
            }
            Ok(())
        }
        DataRange::ComplementOf(r) => visit_dr::<STEPS, _>(r, f),
        DataRange::OneOf(ls) => {
            for l in ls {
                visit_lit(l, f)?;
            }
            Ok(())
        }
        DataRange::DatatypeRestriction(d, fs) => {
            f(EntityRef::Datatype(d.as_str()))?;
            for fr in fs {
                visit_lit(&fr.value, f)?;
            }
            Ok(())
        }
    }
}

fn visit_ce<'a, const STEPS: bool, E>(
    c: &'a ClassExpression,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    use ClassExpression as C;
    if STEPS {
        f(EntityRef::OtherLeaf)?;
    }
    match c {
        C::Class(c) => f(EntityRef::Class(c)),
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for c in cs {
                visit_ce::<STEPS, _>(c, f)?;
            }
            Ok(())
        }
        C::ObjectComplementOf(c) => visit_ce::<STEPS, _>(c, f),
        C::ObjectOneOf(is) => {
            for i in is {
                visit_ind(i, f)?;
            }
            Ok(())
        }
        C::ObjectSomeValuesFrom(p, c) | C::ObjectAllValuesFrom(p, c) => {
            f(EntityRef::ObjectProperty(p.named()))?;
            visit_ce::<STEPS, _>(c, f)
        }
        C::ObjectHasValue(p, i) => {
            f(EntityRef::ObjectProperty(p.named()))?;
            visit_ind(i, f)
        }
        C::ObjectHasSelf(p) => {
            f(EntityRef::SelfRestriction)?;
            f(EntityRef::ObjectProperty(p.named()))
        }
        C::ObjectMinCardinality(_, p, c)
        | C::ObjectMaxCardinality(_, p, c)
        | C::ObjectExactCardinality(_, p, c) => {
            f(EntityRef::ObjectProperty(p.named()))?;
            if let Some(c) = c {
                visit_ce::<STEPS, _>(c, f)?;
            }
            Ok(())
        }
        C::DataSomeValuesFrom(ps, r) | C::DataAllValuesFrom(ps, r) => {
            for p in ps {
                f(EntityRef::DataProperty(p))?;
            }
            visit_dr::<STEPS, _>(r, f)
        }
        C::DataHasValue(p, l) => {
            f(EntityRef::DataProperty(p))?;
            visit_lit(l, f)
        }
        C::DataMinCardinality(_, p, r)
        | C::DataMaxCardinality(_, p, r)
        | C::DataExactCardinality(_, p, r) => {
            f(EntityRef::DataProperty(p))?;
            if let Some(r) = r {
                visit_dr::<STEPS, _>(r, f)?;
            }
            Ok(())
        }
    }
}

/// Walks every entity and leaf in `k` without allocating or cloning IRIs.
#[doc(hidden)]
pub fn visit_axiom_entities<'a, E>(
    k: &'a AxiomKind,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    visit_entities::<false, _>(k, f)
}

/// Also emit a polling step for every expression, including complements
/// and empty operand sets which have no entities of their own.
#[doc(hidden)]
pub fn visit_axiom_structure<'a, E>(
    k: &'a AxiomKind,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    visit_entities::<true, _>(k, f)
}

fn visit_entities<'a, const STEPS: bool, E>(
    k: &'a AxiomKind,
    f: &mut impl FnMut(EntityRef<'a>) -> Result<(), E>,
) -> Result<(), E> {
    use AxiomKind as K;
    match k {
        K::Declaration(e) => visit_entity(e, f),
        K::SubClassOf(a, b) => {
            visit_ce::<STEPS, _>(a, f)?;
            visit_ce::<STEPS, _>(b, f)
        }
        K::EquivalentClasses(cs) => {
            for c in cs {
                visit_ce::<STEPS, _>(c, f)?;
            }
            Ok(())
        }
        K::DisjointClasses(cs) => {
            for c in cs {
                visit_ce::<STEPS, _>(c, f)?;
            }
            Ok(())
        }
        K::DisjointUnion(c, cs) => {
            f(EntityRef::Class(c))?;
            for c in cs {
                visit_ce::<STEPS, _>(c, f)?;
            }
            Ok(())
        }
        K::SubObjectPropertyOf(sub, sup) => {
            match sub {
                SubObjectPropertyExpression::Expression(p) => {
                    f(EntityRef::ObjectProperty(p.named()))?;
                }
                SubObjectPropertyExpression::Chain(ps) => {
                    for p in ps {
                        f(EntityRef::ObjectProperty(p.named()))?;
                    }
                }
            }
            f(EntityRef::ObjectProperty(sup.named()))
        }
        K::EquivalentObjectProperties(ps) => {
            for p in ps {
                f(EntityRef::ObjectProperty(p.named()))?;
            }
            Ok(())
        }
        K::DisjointObjectProperties(ps) => {
            for p in ps {
                f(EntityRef::ObjectProperty(p.named()))?;
            }
            Ok(())
        }
        K::InverseObjectProperties(a, b) => {
            f(EntityRef::ObjectProperty(a.named()))?;
            f(EntityRef::ObjectProperty(b.named()))
        }
        K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
            f(EntityRef::ObjectProperty(p.named()))?;
            visit_ce::<STEPS, _>(c, f)
        }
        K::FunctionalObjectProperty(p)
        | K::InverseFunctionalObjectProperty(p)
        | K::ReflexiveObjectProperty(p)
        | K::IrreflexiveObjectProperty(p)
        | K::SymmetricObjectProperty(p)
        | K::AsymmetricObjectProperty(p)
        | K::TransitiveObjectProperty(p) => f(EntityRef::ObjectProperty(p.named())),
        K::SubDataPropertyOf(a, b) => {
            f(EntityRef::DataProperty(a))?;
            f(EntityRef::DataProperty(b))
        }
        K::EquivalentDataProperties(ps) => {
            for p in ps {
                f(EntityRef::DataProperty(p))?;
            }
            Ok(())
        }
        K::DisjointDataProperties(ps) => {
            for p in ps {
                f(EntityRef::DataProperty(p))?;
            }
            Ok(())
        }
        K::DataPropertyDomain(p, c) => {
            f(EntityRef::DataProperty(p))?;
            visit_ce::<STEPS, _>(c, f)
        }
        K::DataPropertyRange(p, r) => {
            f(EntityRef::DataProperty(p))?;
            visit_dr::<STEPS, _>(r, f)
        }
        K::FunctionalDataProperty(p) => f(EntityRef::DataProperty(p)),
        K::DatatypeDefinition(d, r) => {
            f(EntityRef::Datatype(d.as_str()))?;
            visit_dr::<STEPS, _>(r, f)
        }
        K::HasKey(c, ops, dps) => {
            visit_ce::<STEPS, _>(c, f)?;
            for p in ops {
                f(EntityRef::ObjectProperty(p.named()))?;
            }
            for p in dps {
                f(EntityRef::DataProperty(p))?;
            }
            Ok(())
        }
        K::SameIndividual(is) => {
            for i in is {
                visit_ind(i, f)?;
            }
            Ok(())
        }
        K::DifferentIndividuals(is) => {
            for i in is {
                visit_ind(i, f)?;
            }
            Ok(())
        }
        K::ClassAssertion(c, i) => {
            visit_ce::<STEPS, _>(c, f)?;
            visit_ind(i, f)
        }
        K::ObjectPropertyAssertion(p, a, b) | K::NegativeObjectPropertyAssertion(p, a, b) => {
            f(EntityRef::ObjectProperty(p.named()))?;
            visit_ind(a, f)?;
            visit_ind(b, f)
        }
        K::DataPropertyAssertion(p, a, l) | K::NegativeDataPropertyAssertion(p, a, l) => {
            f(EntityRef::DataProperty(p))?;
            visit_ind(a, f)?;
            visit_lit(l, f)
        }
        K::AnnotationAssertion(p, _, v) => {
            f(EntityRef::AnnotationProperty(p))?;
            if let AnnotationValue::Literal(l) = v {
                visit_lit(l, f)?;
            }
            Ok(())
        }
        K::SubAnnotationPropertyOf(a, b) => {
            f(EntityRef::AnnotationProperty(a))?;
            f(EntityRef::AnnotationProperty(b))
        }
        K::AnnotationPropertyDomain(p, _) | K::AnnotationPropertyRange(p, _) => {
            f(EntityRef::AnnotationProperty(p))
        }
        K::DlSafeRule(rule) => {
            for atom in rule.body.iter().chain(rule.head.iter()) {
                match atom {
                    SwrlAtom::ClassAtom(c, a) => {
                        visit_ce::<STEPS, _>(c, f)?;
                        if let SwrlIArg::Individual(i) = a {
                            visit_ind(i, f)?;
                        } else {
                            f(EntityRef::OtherLeaf)?;
                        }
                    }
                    SwrlAtom::DataRangeAtom(r, a) => {
                        visit_dr::<STEPS, _>(r, f)?;
                        if let SwrlDArg::Literal(l) = a {
                            visit_lit(l, f)?;
                        } else {
                            f(EntityRef::OtherLeaf)?;
                        }
                    }
                    SwrlAtom::ObjectPropertyAtom(p, a, b) => {
                        f(EntityRef::ObjectProperty(p.named()))?;
                        for arg in [a, b] {
                            if let SwrlIArg::Individual(i) = arg {
                                visit_ind(i, f)?;
                            } else {
                                f(EntityRef::OtherLeaf)?;
                            }
                        }
                    }
                    SwrlAtom::DataPropertyAtom(p, a, b) => {
                        f(EntityRef::DataProperty(p))?;
                        if let SwrlIArg::Individual(i) = a {
                            visit_ind(i, f)?;
                        } else {
                            f(EntityRef::OtherLeaf)?;
                        }
                        if let SwrlDArg::Literal(l) = b {
                            visit_lit(l, f)?;
                        } else {
                            f(EntityRef::OtherLeaf)?;
                        }
                    }
                    SwrlAtom::BuiltInAtom(_, args) => {
                        f(EntityRef::OtherLeaf)?;
                        for a in args {
                            if let SwrlDArg::Literal(l) = a {
                                visit_lit(l, f)?;
                            } else {
                                f(EntityRef::OtherLeaf)?;
                            }
                        }
                    }
                    SwrlAtom::SameIndividualAtom(a, b)
                    | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                        for arg in [a, b] {
                            if let SwrlIArg::Individual(i) = arg {
                                visit_ind(i, f)?;
                            } else {
                                f(EntityRef::OtherLeaf)?;
                            }
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

/// The ontology header (structural specification §3): IRI, version IRI, direct imports
/// and ontology annotations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub iri: Option<Iri>,
    pub version_iri: Option<Iri>,
    pub imports: BTreeSet<Iri>,
    pub annotations: BTreeSet<Annotation>,
}

impl DataRange {
    fn try_eq<E>(
        &self,
        other: &Self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        check()?;
        match (self, other) {
            (DataRange::Datatype(a), DataRange::Datatype(b)) => Ok(a == b),
            (DataRange::IntersectionOf(a), DataRange::IntersectionOf(b))
            | (DataRange::UnionOf(a), DataRange::UnionOf(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| x.try_eq(y, c))
            }
            (DataRange::ComplementOf(a), DataRange::ComplementOf(b)) => a.try_eq(b, check),
            (DataRange::OneOf(a), DataRange::OneOf(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (DataRange::DatatypeRestriction(da, fa), DataRange::DatatypeRestriction(db, fb)) => {
                if da != db {
                    return Ok(false);
                }
                try_eq_iter(fa.iter(), fb.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            _ => Ok(false),
        }
    }

    fn try_hash<H: Hasher, E>(
        &self,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        std::mem::discriminant(self).hash(state);
        match self {
            DataRange::Datatype(d) => {
                d.hash(state);
                Ok(())
            }
            DataRange::IntersectionOf(rs) | DataRange::UnionOf(rs) => {
                try_hash_iter(rs.iter(), state, check, |r, s, c| r.try_hash(s, c))
            }
            DataRange::ComplementOf(r) => r.try_hash(state, check),
            DataRange::OneOf(ls) => try_hash_iter(ls.iter(), state, check, |l, s, c| {
                c()?;
                l.hash(s);
                Ok(())
            }),
            DataRange::DatatypeRestriction(d, fs) => {
                d.hash(state);
                try_hash_iter(fs.iter(), state, check, |f, s, c| {
                    c()?;
                    f.hash(s);
                    Ok(())
                })
            }
        }
    }
}

impl ClassExpression {
    fn try_eq<E>(
        &self,
        other: &Self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        use ClassExpression as C;
        check()?;
        match (self, other) {
            (C::Class(a), C::Class(b)) => Ok(a == b),
            (C::ObjectIntersectionOf(a), C::ObjectIntersectionOf(b))
            | (C::ObjectUnionOf(a), C::ObjectUnionOf(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| x.try_eq(y, c))
            }
            (C::ObjectComplementOf(a), C::ObjectComplementOf(b)) => a.try_eq(b, check),
            (C::ObjectOneOf(a), C::ObjectOneOf(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (C::ObjectSomeValuesFrom(pa, ca), C::ObjectSomeValuesFrom(pb, cb))
            | (C::ObjectAllValuesFrom(pa, ca), C::ObjectAllValuesFrom(pb, cb)) => {
                if pa != pb {
                    return Ok(false);
                }
                ca.try_eq(cb, check)
            }
            (C::ObjectHasValue(pa, ia), C::ObjectHasValue(pb, ib)) => Ok(pa == pb && ia == ib),
            (C::ObjectHasSelf(pa), C::ObjectHasSelf(pb)) => Ok(pa == pb),
            (C::ObjectMinCardinality(na, pa, ca), C::ObjectMinCardinality(nb, pb, cb))
            | (C::ObjectMaxCardinality(na, pa, ca), C::ObjectMaxCardinality(nb, pb, cb))
            | (C::ObjectExactCardinality(na, pa, ca), C::ObjectExactCardinality(nb, pb, cb)) => {
                if na != nb || pa != pb {
                    return Ok(false);
                }
                match (ca, cb) {
                    (None, None) => Ok(true),
                    (Some(a), Some(b)) => a.try_eq(b, check),
                    _ => Ok(false),
                }
            }
            (C::DataSomeValuesFrom(pa, ra), C::DataSomeValuesFrom(pb, rb))
            | (C::DataAllValuesFrom(pa, ra), C::DataAllValuesFrom(pb, rb)) => {
                if !try_eq_iter(pa.iter(), pb.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })? {
                    return Ok(false);
                }
                ra.try_eq(rb, check)
            }
            (C::DataHasValue(pa, la), C::DataHasValue(pb, lb)) => Ok(pa == pb && la == lb),
            (C::DataMinCardinality(na, pa, ra), C::DataMinCardinality(nb, pb, rb))
            | (C::DataMaxCardinality(na, pa, ra), C::DataMaxCardinality(nb, pb, rb))
            | (C::DataExactCardinality(na, pa, ra), C::DataExactCardinality(nb, pb, rb)) => {
                if na != nb || pa != pb {
                    return Ok(false);
                }
                match (ra, rb) {
                    (None, None) => Ok(true),
                    (Some(a), Some(b)) => a.try_eq(b, check),
                    _ => Ok(false),
                }
            }
            _ => Ok(false),
        }
    }

    fn try_hash<H: Hasher, E>(
        &self,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        use ClassExpression as C;
        check()?;
        std::mem::discriminant(self).hash(state);
        match self {
            C::Class(c) => {
                c.hash(state);
                Ok(())
            }
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                try_hash_iter(cs.iter(), state, check, |c, s, ch| c.try_hash(s, ch))
            }
            C::ObjectComplementOf(c) => c.try_hash(state, check),
            C::ObjectOneOf(is) => try_hash_iter(is.iter(), state, check, |i, s, ch| {
                ch()?;
                i.hash(s);
                Ok(())
            }),
            C::ObjectSomeValuesFrom(p, c) | C::ObjectAllValuesFrom(p, c) => {
                p.hash(state);
                c.try_hash(state, check)
            }
            C::ObjectHasValue(p, i) => {
                p.hash(state);
                i.hash(state);
                Ok(())
            }
            C::ObjectHasSelf(p) => {
                p.hash(state);
                Ok(())
            }
            C::ObjectMinCardinality(n, p, c)
            | C::ObjectMaxCardinality(n, p, c)
            | C::ObjectExactCardinality(n, p, c) => {
                n.hash(state);
                p.hash(state);
                c.is_some().hash(state);
                if let Some(c) = c {
                    c.try_hash(state, check)?;
                }
                Ok(())
            }
            C::DataSomeValuesFrom(ps, r) | C::DataAllValuesFrom(ps, r) => {
                try_hash_iter(ps.iter(), state, check, |p, s, ch| {
                    ch()?;
                    p.hash(s);
                    Ok(())
                })?;
                r.try_hash(state, check)
            }
            C::DataHasValue(p, l) => {
                p.hash(state);
                l.hash(state);
                Ok(())
            }
            C::DataMinCardinality(n, p, r)
            | C::DataMaxCardinality(n, p, r)
            | C::DataExactCardinality(n, p, r) => {
                n.hash(state);
                p.hash(state);
                r.is_some().hash(state);
                if let Some(r) = r {
                    r.try_hash(state, check)?;
                }
                Ok(())
            }
        }
    }
}

impl SubObjectPropertyExpression {
    fn try_eq<E>(
        &self,
        other: &Self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        check()?;
        match (self, other) {
            (
                SubObjectPropertyExpression::Expression(a),
                SubObjectPropertyExpression::Expression(b),
            ) => Ok(a == b),
            (SubObjectPropertyExpression::Chain(a), SubObjectPropertyExpression::Chain(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            _ => Ok(false),
        }
    }

    fn try_hash<H: Hasher, E>(
        &self,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        std::mem::discriminant(self).hash(state);
        match self {
            SubObjectPropertyExpression::Expression(p) => {
                p.hash(state);
                Ok(())
            }
            SubObjectPropertyExpression::Chain(ps) => {
                try_hash_iter(ps.iter(), state, check, |p, s, c| {
                    c()?;
                    p.hash(s);
                    Ok(())
                })
            }
        }
    }
}

impl AxiomKind {
    /// Structural equality matching [`PartialEq`], polling `check` across nested expressions
    /// and n-ary operand lists so wide axiom cores stop cooperatively on cancellation.
    pub fn try_eq<E>(
        &self,
        other: &Self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        use AxiomKind as K;
        check()?;
        match (self, other) {
            (K::Declaration(a), K::Declaration(b)) => Ok(a == b),
            (K::SubClassOf(a1, a2), K::SubClassOf(b1, b2)) => {
                Ok(a1.try_eq(b1, check)? && a2.try_eq(b2, check)?)
            }
            (K::EquivalentClasses(a), K::EquivalentClasses(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| x.try_eq(y, c))
            }
            (K::DisjointClasses(a), K::DisjointClasses(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| x.try_eq(y, c))
            }
            (K::DisjointUnion(ca, a), K::DisjointUnion(cb, b)) => {
                if ca != cb {
                    return Ok(false);
                }
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| x.try_eq(y, c))
            }
            (K::SubObjectPropertyOf(a1, a2), K::SubObjectPropertyOf(b1, b2)) => {
                Ok(a2 == b2 && a1.try_eq(b1, check)?)
            }
            (K::EquivalentObjectProperties(a), K::EquivalentObjectProperties(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (K::DisjointObjectProperties(a), K::DisjointObjectProperties(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (K::InverseObjectProperties(a1, a2), K::InverseObjectProperties(b1, b2)) => {
                Ok(a1 == b1 && a2 == b2)
            }
            (K::ObjectPropertyDomain(pa, ca), K::ObjectPropertyDomain(pb, cb))
            | (K::ObjectPropertyRange(pa, ca), K::ObjectPropertyRange(pb, cb)) => {
                Ok(pa == pb && ca.try_eq(cb, check)?)
            }
            (K::FunctionalObjectProperty(a), K::FunctionalObjectProperty(b))
            | (K::InverseFunctionalObjectProperty(a), K::InverseFunctionalObjectProperty(b))
            | (K::ReflexiveObjectProperty(a), K::ReflexiveObjectProperty(b))
            | (K::IrreflexiveObjectProperty(a), K::IrreflexiveObjectProperty(b))
            | (K::SymmetricObjectProperty(a), K::SymmetricObjectProperty(b))
            | (K::AsymmetricObjectProperty(a), K::AsymmetricObjectProperty(b))
            | (K::TransitiveObjectProperty(a), K::TransitiveObjectProperty(b)) => Ok(a == b),
            (K::SubDataPropertyOf(a1, a2), K::SubDataPropertyOf(b1, b2)) => {
                Ok(a1 == b1 && a2 == b2)
            }
            (K::EquivalentDataProperties(a), K::EquivalentDataProperties(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (K::DisjointDataProperties(a), K::DisjointDataProperties(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (K::DataPropertyDomain(pa, ca), K::DataPropertyDomain(pb, cb)) => {
                Ok(pa == pb && ca.try_eq(cb, check)?)
            }
            (K::DataPropertyRange(pa, ra), K::DataPropertyRange(pb, rb)) => {
                Ok(pa == pb && ra.try_eq(rb, check)?)
            }
            (K::FunctionalDataProperty(a), K::FunctionalDataProperty(b)) => Ok(a == b),
            (K::DatatypeDefinition(da, ra), K::DatatypeDefinition(db, rb)) => {
                Ok(da == db && ra.try_eq(rb, check)?)
            }
            (K::HasKey(ca, oa, da), K::HasKey(cb, ob, db)) => {
                if oa.len() != ob.len() || da.len() != db.len() {
                    return Ok(false);
                }
                if !ca.try_eq(cb, check)? {
                    return Ok(false);
                }
                if !try_eq_iter(oa.iter(), ob.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })? {
                    return Ok(false);
                }
                try_eq_iter(da.iter(), db.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (K::SameIndividual(a), K::SameIndividual(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (K::DifferentIndividuals(a), K::DifferentIndividuals(b)) => {
                try_eq_iter(a.iter(), b.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (K::ClassAssertion(ca, ia), K::ClassAssertion(cb, ib)) => {
                Ok(ia == ib && ca.try_eq(cb, check)?)
            }
            (K::ObjectPropertyAssertion(pa, a1, a2), K::ObjectPropertyAssertion(pb, b1, b2))
            | (
                K::NegativeObjectPropertyAssertion(pa, a1, a2),
                K::NegativeObjectPropertyAssertion(pb, b1, b2),
            ) => Ok(pa == pb && a1 == b1 && a2 == b2),
            (K::DataPropertyAssertion(pa, ia, la), K::DataPropertyAssertion(pb, ib, lb))
            | (
                K::NegativeDataPropertyAssertion(pa, ia, la),
                K::NegativeDataPropertyAssertion(pb, ib, lb),
            ) => Ok(pa == pb && ia == ib && la == lb),
            (K::AnnotationAssertion(pa, sa, va), K::AnnotationAssertion(pb, sb, vb)) => {
                Ok(pa == pb && sa == sb && va == vb)
            }
            (K::SubAnnotationPropertyOf(a1, a2), K::SubAnnotationPropertyOf(b1, b2)) => {
                Ok(a1 == b1 && a2 == b2)
            }
            (K::AnnotationPropertyDomain(pa, da), K::AnnotationPropertyDomain(pb, db))
            | (K::AnnotationPropertyRange(pa, da), K::AnnotationPropertyRange(pb, db)) => {
                Ok(pa == pb && da == db)
            }
            (K::DlSafeRule(a), K::DlSafeRule(b)) => {
                if !try_eq_iter(a.body.iter(), b.body.iter(), check, SwrlAtom::try_eq)? {
                    return Ok(false);
                }
                try_eq_iter(a.head.iter(), b.head.iter(), check, SwrlAtom::try_eq)
            }
            _ => Ok(false),
        }
    }

    /// Structural hash compatible with [`Self::try_eq`], polling `check` across nested
    /// expressions and n-ary operand lists.
    pub fn try_hash<H: Hasher, E>(
        &self,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        use AxiomKind as K;
        check()?;
        std::mem::discriminant(self).hash(state);
        match self {
            K::Declaration(e) => {
                e.hash(state);
                Ok(())
            }
            K::SubClassOf(a, b) => {
                a.try_hash(state, check)?;
                b.try_hash(state, check)
            }
            K::EquivalentClasses(cs) => {
                try_hash_iter(cs.iter(), state, check, |c, s, ch| c.try_hash(s, ch))
            }
            K::DisjointClasses(cs) => {
                try_hash_iter(cs.iter(), state, check, |c, s, ch| c.try_hash(s, ch))
            }
            K::DisjointUnion(c, cs) => {
                c.hash(state);
                try_hash_iter(cs.iter(), state, check, |x, s, ch| x.try_hash(s, ch))
            }
            K::SubObjectPropertyOf(sub, sup) => {
                sub.try_hash(state, check)?;
                sup.hash(state);
                Ok(())
            }
            K::EquivalentObjectProperties(ps) => {
                try_hash_iter(ps.iter(), state, check, |p, s, ch| {
                    ch()?;
                    p.hash(s);
                    Ok(())
                })
            }
            K::DisjointObjectProperties(ps) => {
                try_hash_iter(ps.iter(), state, check, |p, s, ch| {
                    ch()?;
                    p.hash(s);
                    Ok(())
                })
            }
            K::InverseObjectProperties(a, b) => {
                a.hash(state);
                b.hash(state);
                Ok(())
            }
            K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                p.hash(state);
                c.try_hash(state, check)
            }
            K::FunctionalObjectProperty(p)
            | K::InverseFunctionalObjectProperty(p)
            | K::ReflexiveObjectProperty(p)
            | K::IrreflexiveObjectProperty(p)
            | K::SymmetricObjectProperty(p)
            | K::AsymmetricObjectProperty(p)
            | K::TransitiveObjectProperty(p) => {
                p.hash(state);
                Ok(())
            }
            K::SubDataPropertyOf(a, b) => {
                a.hash(state);
                b.hash(state);
                Ok(())
            }
            K::EquivalentDataProperties(ps) => {
                try_hash_iter(ps.iter(), state, check, |p, s, ch| {
                    ch()?;
                    p.hash(s);
                    Ok(())
                })
            }
            K::DisjointDataProperties(ps) => try_hash_iter(ps.iter(), state, check, |p, s, ch| {
                ch()?;
                p.hash(s);
                Ok(())
            }),
            K::DataPropertyDomain(p, c) => {
                p.hash(state);
                c.try_hash(state, check)
            }
            K::DataPropertyRange(p, r) => {
                p.hash(state);
                r.try_hash(state, check)
            }
            K::FunctionalDataProperty(p) => {
                p.hash(state);
                Ok(())
            }
            K::DatatypeDefinition(d, r) => {
                d.hash(state);
                r.try_hash(state, check)
            }
            K::HasKey(c, ops, dps) => {
                c.try_hash(state, check)?;
                try_hash_iter(ops.iter(), state, check, |p, s, ch| {
                    ch()?;
                    p.hash(s);
                    Ok(())
                })?;
                try_hash_iter(dps.iter(), state, check, |p, s, ch| {
                    ch()?;
                    p.hash(s);
                    Ok(())
                })
            }
            K::SameIndividual(is) => try_hash_iter(is.iter(), state, check, |i, s, ch| {
                ch()?;
                i.hash(s);
                Ok(())
            }),
            K::DifferentIndividuals(is) => try_hash_iter(is.iter(), state, check, |i, s, ch| {
                ch()?;
                i.hash(s);
                Ok(())
            }),
            K::ClassAssertion(c, i) => {
                c.try_hash(state, check)?;
                i.hash(state);
                Ok(())
            }
            K::ObjectPropertyAssertion(p, a, b) | K::NegativeObjectPropertyAssertion(p, a, b) => {
                p.hash(state);
                a.hash(state);
                b.hash(state);
                Ok(())
            }
            K::DataPropertyAssertion(p, a, l) | K::NegativeDataPropertyAssertion(p, a, l) => {
                p.hash(state);
                a.hash(state);
                l.hash(state);
                Ok(())
            }
            K::AnnotationAssertion(p, s, v) => {
                p.hash(state);
                s.hash(state);
                v.hash(state);
                Ok(())
            }
            K::SubAnnotationPropertyOf(a, b) => {
                a.hash(state);
                b.hash(state);
                Ok(())
            }
            K::AnnotationPropertyDomain(p, d) | K::AnnotationPropertyRange(p, d) => {
                p.hash(state);
                d.hash(state);
                Ok(())
            }
            K::DlSafeRule(rule) => {
                try_hash_iter(rule.body.iter(), state, check, SwrlAtom::try_hash)?;
                try_hash_iter(rule.head.iter(), state, check, SwrlAtom::try_hash)
            }
        }
    }
}

impl SwrlAtom {
    fn try_eq<E>(
        &self,
        other: &Self,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        check()?;
        match (self, other) {
            (SwrlAtom::ClassAtom(ca, aa), SwrlAtom::ClassAtom(cb, ab)) => {
                Ok(aa == ab && ca.try_eq(cb, check)?)
            }
            (SwrlAtom::DataRangeAtom(ra, aa), SwrlAtom::DataRangeAtom(rb, ab)) => {
                Ok(aa == ab && ra.try_eq(rb, check)?)
            }
            (
                SwrlAtom::ObjectPropertyAtom(pa, a1, a2),
                SwrlAtom::ObjectPropertyAtom(pb, b1, b2),
            ) => Ok(pa == pb && a1 == b1 && a2 == b2),
            (SwrlAtom::DataPropertyAtom(pa, a1, a2), SwrlAtom::DataPropertyAtom(pb, b1, b2)) => {
                Ok(pa == pb && a1 == b1 && a2 == b2)
            }
            (SwrlAtom::BuiltInAtom(ba, aa), SwrlAtom::BuiltInAtom(bb, ab)) => {
                if ba != bb {
                    return Ok(false);
                }
                try_eq_iter(aa.iter(), ab.iter(), check, |x, y, c| {
                    c()?;
                    Ok(x == y)
                })
            }
            (SwrlAtom::SameIndividualAtom(a1, a2), SwrlAtom::SameIndividualAtom(b1, b2))
            | (
                SwrlAtom::DifferentIndividualsAtom(a1, a2),
                SwrlAtom::DifferentIndividualsAtom(b1, b2),
            ) => Ok(a1 == b1 && a2 == b2),
            _ => Ok(false),
        }
    }

    fn try_hash<H: Hasher, E>(
        &self,
        state: &mut H,
        check: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        check()?;
        std::mem::discriminant(self).hash(state);
        match self {
            SwrlAtom::ClassAtom(c, a) => {
                c.try_hash(state, check)?;
                a.hash(state);
                Ok(())
            }
            SwrlAtom::DataRangeAtom(r, a) => {
                r.try_hash(state, check)?;
                a.hash(state);
                Ok(())
            }
            SwrlAtom::ObjectPropertyAtom(p, a, b) => {
                p.hash(state);
                a.hash(state);
                b.hash(state);
                Ok(())
            }
            SwrlAtom::DataPropertyAtom(p, a, b) => {
                p.hash(state);
                a.hash(state);
                b.hash(state);
                Ok(())
            }
            SwrlAtom::BuiltInAtom(bi, args) => {
                bi.hash(state);
                try_hash_iter(args.iter(), state, check, |x, s, c| {
                    c()?;
                    x.hash(s);
                    Ok(())
                })
            }
            SwrlAtom::SameIndividualAtom(a, b) | SwrlAtom::DifferentIndividualsAtom(a, b) => {
                a.hash(state);
                b.hash(state);
                Ok(())
            }
        }
    }
}

fn try_eq_iter<'a, T: 'a, E, F>(
    a: impl ExactSizeIterator<Item = &'a T>,
    b: impl ExactSizeIterator<Item = &'a T>,
    check: &mut F,
    mut eq: impl FnMut(&'a T, &'a T, &mut F) -> Result<bool, E>,
) -> Result<bool, E>
where
    F: FnMut() -> Result<(), E>,
{
    if a.len() != b.len() {
        return Ok(false);
    }
    for (x, y) in a.zip(b) {
        if !eq(x, y, check)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn try_hash_iter<'a, T: 'a, H: Hasher, E, F>(
    iter: impl ExactSizeIterator<Item = &'a T>,
    state: &mut H,
    check: &mut F,
    mut hash: impl FnMut(&'a T, &mut H, &mut F) -> Result<(), E>,
) -> Result<(), E>
where
    F: FnMut() -> Result<(), E>,
{
    iter.len().hash(state);
    for item in iter {
        hash(item, state, check)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiset_extend_preserves_sorted_invariant_on_iterator_panic() {
        struct PanicAfterOne(bool);
        impl Iterator for PanicAfterOne {
            type Item = i32;
            fn next(&mut self) -> Option<Self::Item> {
                if !self.0 {
                    self.0 = true;
                    Some(2)
                } else {
                    panic!("iterator failed mid-extend");
                }
            }
        }

        let mut ms = Multiset::from([2, 4]);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ms.extend(PanicAfterOne(false));
        }));
        assert!(res.is_err());
        assert!(
            ms.as_slice().is_sorted(),
            "Multiset must remain sorted after iterator panic, got {:?}",
            ms.as_slice()
        );
        assert_eq!(ms, Multiset::from(ms.as_slice().to_vec()));
        assert_eq!(
            ms.has_duplicates(),
            ms.as_slice().windows(2).any(|w| w[0] == w[1])
        );
    }

    #[test]
    fn multiset_extend_preserves_sorted_invariant_on_ord_panic() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

        #[derive(Clone, Debug)]
        struct PanicOrd {
            value: i32,
            should_panic: Arc<AtomicBool>,
        }

        impl PartialEq for PanicOrd {
            fn eq(&self, other: &Self) -> bool {
                self.value == other.value
            }
        }
        impl Eq for PanicOrd {}
        impl PartialOrd for PanicOrd {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for PanicOrd {
            fn cmp(&self, other: &Self) -> Ordering {
                if self.should_panic.load(AtomicOrdering::SeqCst) {
                    panic!("Ord::cmp panicked during extend");
                }
                self.value.cmp(&other.value)
            }
        }

        let flag = Arc::new(AtomicBool::new(false));
        let item = |value| PanicOrd {
            value,
            should_panic: Arc::clone(&flag),
        };
        let mut ms = Multiset::from([item(2), item(4)]);
        flag.store(true, AtomicOrdering::SeqCst);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ms.extend([item(2)]);
        }));
        flag.store(false, AtomicOrdering::SeqCst);
        assert!(res.is_err());
        assert!(
            ms.as_slice().is_sorted(),
            "Multiset must remain sorted after Ord panic, got {:?}",
            ms.as_slice()
        );
        assert_eq!(ms, Multiset::from(ms.as_slice().to_vec()));
        assert_eq!(
            ms.has_duplicates(),
            ms.as_slice().windows(2).any(|w| w[0] == w[1])
        );
    }

    #[test]
    fn try_mentions_matches_all_positions_and_stops_on_cancellation() {
        let ann_prop = AnnotationProperty::new("http://ex.org/annProp");
        let nested_prop = AnnotationProperty::new("http://ex.org/nestedProp");
        let nested_val = Iri::new("http://ex.org/nestedVal").unwrap();
        let dt = "http://ex.org/CustomDt";
        let ax = Axiom::new(AxiomKind::AnnotationAssertion(
            ann_prop.clone(),
            AnnotationSubject::Iri(Iri::new("http://ex.org/subj").unwrap()),
            AnnotationValue::Literal(Literal::typed("42", dt)),
        ))
        .annotated(Annotation {
            property: nested_prop.clone(),
            value: AnnotationValue::Iri(nested_val.clone()),
            annotations: Default::default(),
        });
        for hit in [
            "http://ex.org/annProp",
            "http://ex.org/subj",
            dt,
            "http://ex.org/nestedProp",
            "http://ex.org/nestedVal",
        ] {
            assert!(ax.mentions(hit), "expected mentions({hit}) to be true");
        }
        assert!(!ax.mentions("http://ex.org/absent"));

        // Plain/xsd:string literals do not register xsd:string in signature/mentions.
        let plain = Axiom::new(AxiomKind::AnnotationAssertion(
            ann_prop,
            AnnotationSubject::Iri(Iri::new("http://ex.org/subj").unwrap()),
            AnnotationValue::Literal(Literal::simple("hello")),
        ));
        assert!(!plain.mentions(vocab::XSD_STRING));

        // Large n-ary axiom stops immediately when `check` returns Err.
        let huge = Axiom::disjoint_classes(
            (0..500).map(|i| ClassExpression::Class(Class::new(format!("http://ex.org/C{i}")))),
        );
        let mut checks = 0usize;
        let stopped = huge.try_mentions("http://ex.org/Missing", &mut || {
            checks += 1;
            if checks >= 3 { Err(()) } else { Ok(()) }
        });
        assert_eq!(stopped, Err(()));
        assert_eq!(checks, 3);
    }

    #[test]
    fn try_eq_and_try_hash_match_structural_equality_and_stop_on_cancellation() {
        use std::collections::hash_map::DefaultHasher;

        let hash_of = |ax: &Axiom| -> u64 {
            let mut h = DefaultHasher::new();
            ax.try_hash::<_, std::convert::Infallible>(&mut h, &mut || Ok(()))
                .unwrap();
            h.finish()
        };

        let nested_ann = |i: usize| Annotation {
            property: AnnotationProperty::new(format!("http://ex.org/p{i}")),
            value: AnnotationValue::Literal(Literal::simple(format!("v{i}"))),
            annotations: [Annotation::comment("inner")].into_iter().collect(),
        };

        let a = Axiom::disjoint_classes(
            (0..200).map(|i| ClassExpression::Class(Class::new(format!("http://ex.org/C{i}")))),
        )
        .annotated(nested_ann(1))
        .annotated(nested_ann(2));
        let b = a.clone();
        let c = a.clone().annotated(nested_ann(3));

        assert!(
            a.try_eq::<std::convert::Infallible>(&b, &mut || Ok(()))
                .unwrap()
        );
        assert_eq!(hash_of(&a), hash_of(&b));
        assert!(
            !a.try_eq::<std::convert::Infallible>(&c, &mut || Ok(()))
                .unwrap()
        );
        assert!(
            a.kind
                .try_eq::<std::convert::Infallible>(&c.kind, &mut || Ok(()))
                .unwrap()
        );

        // Cancellation interrupts mid-hash on a wide axiom core.
        let mut hash_checks = 0usize;
        let mut h = DefaultHasher::new();
        let res = a.kind.try_hash(&mut h, &mut || {
            hash_checks += 1;
            if hash_checks >= 5 { Err(()) } else { Ok(()) }
        });
        assert_eq!(res, Err(()));
        assert_eq!(hash_checks, 5);

        // Cancellation interrupts mid-equality on two equal wide cores.
        let mut eq_checks = 0usize;
        let res = a.kind.try_eq(&b.kind, &mut || {
            eq_checks += 1;
            if eq_checks >= 6 { Err(()) } else { Ok(()) }
        });
        assert_eq!(res, Err(()));
        assert_eq!(eq_checks, 6);

        // Cancellation interrupts mid-equality on two large equal annotation sets.
        let big_anns: BTreeSet<Annotation> = (0..200).map(nested_ann).collect();
        let big_anns_copy = big_anns.clone();
        let mut ann_checks = 0usize;
        let res = Annotation::try_set_eq(&big_anns, &big_anns_copy, &mut || {
            ann_checks += 1;
            if ann_checks >= 7 { Err(()) } else { Ok(()) }
        });
        assert_eq!(res, Err(()));
        assert_eq!(ann_checks, 7);
    }

    #[test]
    fn set_insert_hook_nested_scopes_and_suspend_restore_outer_entry() {
        use std::cell::Cell;

        fn cmp_tag<T>(ctx: *const (), _a: &T, _b: &T) -> Ordering {
            // SAFETY: `ctx` points to a stack-local `Cell<usize>` alive for `with_entry`.
            let counter = unsafe { &*ctx.cast::<Cell<usize>>() };
            counter.set(counter.get() + 1);
            Ordering::Equal
        }

        static VTABLE: set_insert_hook::Vtable = set_insert_hook::Vtable {
            cmp_ce: cmp_tag::<ClassExpression>,
            cmp_dr: cmp_tag::<DataRange>,
            cmp_dp: cmp_tag::<DataProperty>,
            cmp_facet: cmp_tag::<FacetRestriction>,
            cmp_ind: cmp_tag::<Individual>,
            cmp_lit: cmp_tag::<Literal>,
            cmp_ope: cmp_tag::<ObjectPropertyExpression>,
        };

        let a = DataProperty::new("urn:a");
        let b = DataProperty::new("urn:b");
        let outer_hits = Cell::new(0usize);
        let inner_hits = Cell::new(0usize);
        let outer = set_insert_hook::Entry {
            ctx: std::ptr::from_ref(&outer_hits).cast(),
            vtable: &VTABLE,
        };
        let inner = set_insert_hook::Entry {
            ctx: std::ptr::from_ref(&inner_hits).cast(),
            vtable: &VTABLE,
        };

        assert!(!set_insert_hook::is_active());
        assert_eq!(a.cmp(&b), Ordering::Less);

        // SAFETY: `outer_hits` and `inner_hits` outlive their respective `with_entry` calls.
        unsafe {
            set_insert_hook::with_entry(&outer, || {
                assert!(set_insert_hook::is_active());
                assert_eq!(a.cmp(&b), Ordering::Equal);
                assert_eq!(outer_hits.get(), 1);

                set_insert_hook::suspend(|| {
                    assert!(!set_insert_hook::is_active());
                    assert_eq!(a.cmp(&b), Ordering::Less);
                });
                assert!(set_insert_hook::is_active());
                assert_eq!(outer_hits.get(), 1);

                set_insert_hook::with_entry(&inner, || {
                    assert_eq!(a.cmp(&b), Ordering::Equal);
                    assert_eq!(inner_hits.get(), 1);
                    assert_eq!(outer_hits.get(), 1);
                });

                // Outer entry is restored after inner returns.
                assert_eq!(a.cmp(&b), Ordering::Equal);
                assert_eq!(outer_hits.get(), 2);

                // Outer entry is also restored if an inner scope unwinds.
                let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    set_insert_hook::with_entry(&inner, || {
                        assert_eq!(a.cmp(&b), Ordering::Equal);
                        panic!("inner scope unwind");
                    });
                }));
                assert!(unwound.is_err());
                assert_eq!(inner_hits.get(), 2);
                assert!(set_insert_hook::is_active());
                assert_eq!(a.cmp(&b), Ordering::Equal);
                assert_eq!(outer_hits.get(), 3);
            });
        }

        assert!(!set_insert_hook::is_active());
        assert_eq!(a.cmp(&b), Ordering::Less);
    }
}
