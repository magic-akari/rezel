package go127

type Box[T any] struct{}

func (box Box[T]) Map[U any]
(transform func(T) U) U {
	panic("unreachable")
}
