//! An app can hold the pointer: at one position, or in an area of its window. A game does this to
//! turn the camera with the mouse. While the app holds the pointer, it gets only the movement.

use smithay::input::pointer::PointerHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::RegionAttributes;
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};

use super::State;

/// How an app holds the pointer.
pub enum Hold {
    /// The pointer does not move.
    Locked,
    /// The pointer stays in the surface, and in this area of it.
    Confined(Option<RegionAttributes>),
}

fn is_in(region: Option<&RegionAttributes>, position: Point<f64, Logical>) -> bool {
    region.is_none_or(|region| region.contains(position.to_i32_round()))
}

impl Hold {
    /// Whether the pointer can go to this position on the surface.
    pub fn allows(&self, position: Point<f64, Logical>) -> bool {
        match self {
            Self::Locked => false,
            Self::Confined(region) => is_in(region.as_ref(), position),
        }
    }
}

/// The hold of the surface that has the pointer. `position` is relative to the surface.
pub fn hold_of(
    surface: &WlSurface,
    pointer: &PointerHandle<State>,
    position: Point<f64, Logical>,
) -> Option<Hold> {
    with_pointer_constraint(surface, pointer, |constraint| {
        let constraint = constraint.filter(|constraint| constraint.is_active())?;
        // A hold can be for only a part of the surface.
        is_in(constraint.region(), position).then(|| match &*constraint {
            PointerConstraint::Locked(_) => Hold::Locked,
            PointerConstraint::Confined(confined) => Hold::Confined(confined.region().cloned()),
        })
    })
}

impl State {
    fn person_with_pointer(&self, pointer: &PointerHandle<Self>) -> Option<usize> {
        let mut people = self.people.iter();
        people.position(|person| person.seat.get_pointer().as_ref() == Some(pointer))
    }

    /// Starts the hold of the surface that has the pointer, if its app asked for one.
    pub fn hold_pointer(&self, person: usize) {
        let pointer = self.people[person].seat.get_pointer();
        let pointer = pointer.expect("each seat has a pointer");
        let position = pointer.current_location();
        let Some((surface, corner)) = self.surface_at(position) else {
            return;
        };
        if pointer.current_focus().as_ref() != Some(&surface) {
            return;
        }
        with_pointer_constraint(&surface, &pointer, |constraint| {
            if let Some(constraint) = constraint
                && !constraint.is_active()
                && is_in(constraint.region(), position - corner)
            {
                constraint.activate();
            }
        });
    }
}

impl PointerConstraintsHandler for State {
    // The pointer of an agent has no person, so its apps cannot hold it.
    fn new_constraint(&mut self, _: &WlSurface, pointer: &PointerHandle<Self>) {
        if let Some(person) = self.person_with_pointer(pointer) {
            self.update_pointer(person);
            // An app often asks while the user presses a button. Then the pointer did not move.
            self.hold_pointer(person);
        }
    }

    /// The app says where the pointer must be after the end of the hold.
    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let is_active = with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|constraint| constraint.is_active())
        });
        let Some(person) = self.person_with_pointer(pointer).filter(|_| is_active) else {
            return;
        };
        let under = self.surface_at(pointer.current_location());
        let Some((_, corner)) = under.filter(|(under, _)| under == surface) else {
            return;
        };
        let area = self.screens[self.people[person].screen].area();
        let end = area.loc + area.size.to_point();
        let target = corner + location;
        let x = target.x.clamp(area.loc.x, end.x - 1.0);
        pointer.set_location((x, target.y.clamp(area.loc.y, end.y - 1.0)).into());
        self.backend.request_redraw(None);
    }
}

smithay::delegate_pointer_constraints!(State);
smithay::delegate_relative_pointer!(State);

#[cfg(test)]
mod tests {
    use smithay::utils::Rectangle;
    use smithay::wayland::compositor::RectangleKind;

    use super::*;

    #[test]
    fn a_held_pointer_stays_in_its_area() {
        let area = Rectangle::new((10, 10).into(), (100, 50).into());
        let area = RegionAttributes {
            rects: vec![(RectangleKind::Add, area)],
        };
        let hold = Hold::Confined(Some(area));
        assert!(hold.allows((20.0, 20.0).into()));
        assert!(!hold.allows((5.0, 20.0).into()));
        assert!(Hold::Confined(None).allows((5000.0, -3.0).into()));
        assert!(!Hold::Locked.allows((20.0, 20.0).into()));
    }
}
