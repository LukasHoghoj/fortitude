subroutine s(a, b, c)
implicit real(8) (a-h,o-z), integer (i-n)
implicit character*4 (c)
character d*4
a=2 .plus. 3
a = .negate. b
a = b .plus. .negate. c*2
if (a .close. b) c = a .plus. b
end subroutine s
